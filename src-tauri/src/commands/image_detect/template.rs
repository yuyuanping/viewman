use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauri::{Emitter, Manager, State};

use crate::commands::{flush, lock_ignoring_poison, workers};
use crate::db;
use crate::scanner;

use super::SigUpdate;
use super::{AppState, MapErrStr};

/// 模板匹配的一条命中：图片 id + 与模板的指纹距离
/// （两枚感知哈希的距离**求和**，见 template_distance）
#[derive(Clone, serde::Serialize)]
pub struct TemplateMatch {
    pub id: String,
    pub distance: u32,
}

/// 模板匹配结论：按距离升序的命中清单 + 解不出指纹而没参与比对的张数
/// + 滑杆建议起点（knee 自适应：每个模板的相似带尾巴位置不同）
#[derive(Clone, serde::Serialize)]
pub struct TemplateMatchResult {
    pub matches: Vec<TemplateMatch>,
    pub skipped: usize,
    pub suggested_threshold: u32,
    pub algorithm: &'static str,
    pub indexed: usize,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<super::DinoBatchStats>,
}

/// knee 自适应阈值：命中距离排好序后找相邻距离间最大的断裂口，建议起点卡在
/// 口子前。口子太小（<6 位，说明洪峰是平滑过渡、没有天然分界）就退回历史
/// 默认 32——比盲目给上限更稳。
const KNEE_MIN_GAP: u32 = 6;
const KNEE_FALLBACK: u32 = 32;

fn knee_threshold(sorted_distances: &[u32]) -> u32 {
    if sorted_distances.len() < 8 {
        return KNEE_FALLBACK;
    }
    let (mut best_gap, mut at) = (0u32, KNEE_FALLBACK);
    for pair in sorted_distances.windows(2) {
        let gap = pair[1] - pair[0];
        if gap > best_gap {
            best_gap = gap;
            at = pair[0];
        }
    }
    if best_gap < KNEE_MIN_GAP {
        return KNEE_FALLBACK;
    }
    at.clamp(8, TEMPLATE_DISTANCE_MAX)
}

/// 命中距离上限：与前端滑杆上限一致（48）。曾经想放到 64"让前端自己收"，
/// 实测 sum≤64 有 11.4 万条命中——返回值白扛 6 MB、元数据再现查 45 MB，
/// 纯属把洪峰搬过 IPC；滑杆之外的命中本来就显示不出来，不传。
pub(crate) const TEMPLATE_DISTANCE_MAX: u32 = 48;

/// 模板匹配的距离：两枚感知哈希的汉明距离**求和**，不取大。
/// 取大是相似分组那边的从严口径——分组宁可漏不掉；以图搜图要的是召回，
/// 一路指纹漂远（缩放/裁剪/重编码专门动 dHash 的相邻梯度）不该把整对否掉：
/// 实测重存副本 dHash 就能漂 5~10 位，极端缩略图到 10+，取大时模板只认出
/// pHash 也近的那一小半，求和后另一路够近就还有机会进清单，收不收由人拖滑杆。
pub(crate) fn template_distance(phash: u64, dhash: u64, t_phash: u64, t_dhash: u64) -> u32 {
    (phash ^ t_phash).count_ones() + (dhash ^ t_dhash).count_ones()
}

fn template_distance_to_rotations(
    phash: u64,
    dhash: u64,
    template_rotations: &[(u64, u64); 4],
) -> u32 {
    template_rotations
        .iter()
        .map(|&(t_phash, t_dhash)| template_distance(phash, dhash, t_phash, t_dhash))
        .min()
        .unwrap_or(u32::MAX)
}

/// 模板匹配的进度事件负载（事件名 template-progress）：只报补算指纹的张数
#[derive(Clone, serde::Serialize)]
struct TemplateProgress {
    processed: usize,
    total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'static str>,
}

/// 以一张图为模板找库里的相似图（以图搜图）：模板算四个方向的双指纹，和全库逐一比汉明距离。
/// 只做一趟一对一比对（18.6 万条毫秒级），指纹缺的现补（落库，下次就是零头）。
/// 模板自己不进结果；同图副本距离 0，是最先该看到的那批。
#[tauri::command]
pub async fn find_images_like_template(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    image_id: String,
) -> Result<TemplateMatchResult, String> {
    if !crate::scanner::ffmpeg_available() {
        return Err("未检测到 ffmpeg，无法计算图片指纹。请安装 ffmpeg 并加入 PATH。".into());
    }
    // 与相似检测同一口径：只比扫描范围内的图，文件已不在磁盘上的不参与
    let mut rows: Vec<db::ImageSig> = {
        let conn = state.db.lock().map_err_str()?;
        let roots = crate::commands::settings::load_roots(
            &conn,
            crate::commands::settings::IMAGE_SCAN_ROOTS_KEY,
        );
        db::get_image_sigs_scoped(&conn, &roots).map_err_str()?
    };
    let result =
        tauri::async_runtime::spawn_blocking(move || -> Result<TemplateMatchResult, String> {
            // 与相似检测同一口径：文件已不在磁盘上的不参与（逐文件 stat 挪进阻塞线程）
            rows.retain(|row| Path::new(&row.path).exists());
            let template_at = rows
                .iter()
                .position(|row| row.id == image_id)
                .ok_or_else(|| "模板图已不在库里（可能刚被删除或移出扫描范围）。".to_string())?;
            let mut pairs: Vec<Option<(u64, u64)>> =
                rows.iter().map(|row| row.cached_sigs()).collect();
            // 生成模板的四向指纹；方向 0 仍以新鲜缓存为准，兼容现有库内哈希。
            let mut template_rotations = scanner::image_hash_rotations(&rows[template_at].path)
                .ok_or_else(|| "模板图解不出画面，没法当模板。".to_string())?;
            if pairs[template_at].is_none() {
                let (phash, dhash) = template_rotations[0];
                pairs[template_at] = Some((phash, dhash));
                let row = &rows[template_at];
                if let Ok(conn) = app.state::<AppState>().db.lock() {
                    let _ = db::save_image_sigs(
                        &conn,
                        &[(
                            row.id.clone(),
                            phash as i64,
                            dhash as i64,
                            row.modified_at.clone(),
                        )],
                    );
                }
            }
            template_rotations[0] = pairs[template_at].unwrap();

            // 缺指纹的现补：复用重复检测那套按线程分片的补算（进度推到 template-progress 频道），
            // 补出来的直接拿进比对，落库留给下一趟当缓存
            let need: Vec<usize> = (0..rows.len())
                .filter(|&i| i != template_at && pairs[i].is_none())
                .collect();
            let _ = app.emit(
                "template-progress",
                TemplateProgress {
                    processed: 0,
                    total: need.len(),
                    stage: None,
                },
            );
            let (fresh, skipped) = ensure_sigs_for_template(&app, &rows, &need);
            let mut fresh_by_id: HashMap<String, (u64, u64)> =
                fresh.into_iter().map(|(id, p, d)| (id, (p, d))).collect();

            let mut matches: Vec<TemplateMatch> = Vec::new();
            for (index, row) in rows.iter().enumerate() {
                if index == template_at {
                    continue;
                }
                let sigs = fresh_by_id.remove(&row.id).or_else(|| pairs[index]);
                // 解不出画面的进不了比对：返回值里带上张数，别让"没匹配"被当成定论
                if let Some((phash, dhash)) = sigs {
                    let dd = template_distance_to_rotations(phash, dhash, &template_rotations);
                    if dd <= TEMPLATE_DISTANCE_MAX {
                        matches.push(TemplateMatch {
                            id: row.id.clone(),
                            distance: dd,
                        });
                    }
                }
            }
            matches.sort_by(|a, b| a.distance.cmp(&b.distance).then_with(|| a.id.cmp(&b.id)));
            let suggested = knee_threshold(&matches.iter().map(|m| m.distance).collect::<Vec<_>>());
            Ok(TemplateMatchResult {
                matches,
                skipped,
                suggested_threshold: suggested,
                algorithm: "hash",
                indexed: rows.len().saturating_sub(skipped),
                total: rows.len(),
                batch: None,
            })
        })
        .await
        .map_err_str()??;

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_distance_uses_the_closest_orientation() {
        let rotations = [(u64::MAX, u64::MAX), (0, 0), (u64::MAX, 0), (0, u64::MAX)];
        assert_eq!(template_distance(0, 0, rotations[0].0, rotations[0].1), 128);
        assert_eq!(template_distance_to_rotations(0, 0, &rotations), 0);
    }
}

/// 模板匹配里补缺失指纹：与 ensure_sigs 同一套线程分片和落库节奏，
/// 但不回填 pairs（调用方只需要"这次算出了什么"），返回 (新指纹清单, 解不出图的张数)。
fn ensure_sigs_for_template(
    app: &tauri::AppHandle,
    rows: &[db::ImageSig],
    indexes: &[usize],
) -> (Vec<(String, u64, u64)>, usize) {
    const EMIT_EVERY: usize = 256;
    const FLUSH_EVERY: usize = 64;
    let total = indexes.len();
    let mut fresh = std::sync::Mutex::new(Vec::<(String, u64, u64)>::new());
    let done = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let threads = workers(total);

    std::thread::scope(|s| {
        for slot in 0..threads {
            let (fresh, done, failed) = (&fresh, &done, &failed);
            s.spawn(move || {
                let mut batch: Vec<SigUpdate> = Vec::with_capacity(FLUSH_EVERY);
                for (n, &index) in indexes.iter().enumerate() {
                    if n % threads != slot {
                        continue;
                    }
                    let row = &rows[index];
                    if let Some((phash, dhash)) = scanner::image_hashes(&row.path) {
                        lock_ignoring_poison(fresh).push((row.id.clone(), phash, dhash));
                        batch.push((
                            row.id.clone(),
                            phash as i64,
                            dhash as i64,
                            row.modified_at.clone(),
                        ));
                    } else {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                    if batch.len() >= FLUSH_EVERY {
                        let _ = flush(app, &mut batch, db::save_image_sigs);
                    }
                    let processed = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if processed % EMIT_EVERY == 0 || processed == total {
                        let _ = app.emit(
                            "template-progress",
                            TemplateProgress {
                                processed,
                                total,
                                stage: None,
                            },
                        );
                    }
                }
                if !batch.is_empty() {
                    let _ = flush(app, &mut batch, db::save_image_sigs);
                }
            });
        }
    });

    let fresh = std::mem::take(fresh.get_mut().unwrap_or_else(|e| e.into_inner()));
    (fresh, failed.into_inner())
}
