use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use sha2::{Digest, Sha256};
use tauri::{Emitter, Manager, State};

use super::TemplateMatchResult;
use crate::commands::{clear_cancel, is_cancelled, AppState, MapErrStr};
use crate::db;

const MODEL_REVISION: &str = "6b18bc9e56e5c348bf8371b8825bb99d109dec49";
const MODEL_SHA256: &str = "3afdc8bc63b50558d6e5770f5b799bb82455c2311183a2de43803f343a29d917";
const MODEL_SIZE: usize = 24_451_943;
const MODEL_FILE: &str = "dinov2-small-quantized.onnx";
const EMBEDDING_DIM: usize = db::DINO_EMBEDDING_BYTES;
pub(super) const EMBEDDING_BYTES: usize = EMBEDDING_DIM;
const INPUT_SIZE: usize = 224;
const DINO_MAX_DISTANCE: u32 = 48;
const CANCEL_TASK: &str = "dino";
pub(super) const DEFAULT_BATCH_SIZE: usize = 100;
pub(super) const MAX_BATCH_SIZE: usize = 1000;

pub(super) type EmbeddingUpdate = (String, Option<String>, Vec<u8>);

#[derive(Clone, Debug, serde::Serialize)]
pub struct DinoBatchStats {
    pub processed: usize,
    pub remaining: usize,
    pub cancelled: bool,
}

/// 同一数据库只允许一个进程生成向量；进程退出或崩溃时系统自动释放锁。
pub(super) fn acquire_index_lock(db_path: &Path) -> Result<File, String> {
    let path = db_path.with_extension("dino.lock");
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("打开 DINOv2 索引锁失败：{e}"))?;
    file.try_lock()
        .map_err(|e| format!("另一个 DINOv2 索引任务正在运行，请先停止它或只搜索已有索引：{e}"))?;
    Ok(file)
}

pub(super) fn load_embeddings(
    conn: &rusqlite::Connection,
    rows: &[db::DinoImage],
) -> Result<HashMap<String, Vec<u8>>, String> {
    let versions: HashMap<_, _> = rows
        .iter()
        .map(|row| (row.id.as_str(), &row.modified_at))
        .collect();
    Ok(db::get_dino_embeddings(conn)
        .map_err_str()?
        .into_iter()
        .filter(|(id, modified, vector)| {
            versions
                .get(id.as_str())
                .is_some_and(|version| *version == modified)
                && (vector.is_empty() || vector.len() == EMBEDDING_BYTES)
        })
        .map(|(id, _, vector)| (id, vector))
        .collect())
}

/// 空向量是解码失败的检查点；文件变化会由数据库触发器作废，避免坏图占满每一批。
pub(super) fn plan_batch<'a>(
    rows: &'a [db::DinoImage],
    embeddings: &HashMap<String, Vec<u8>>,
    limit: usize,
    template_id: Option<&str>,
) -> Vec<&'a db::DinoImage> {
    let mut pending = Vec::new();
    if limit == 0 {
        return pending;
    }
    if let Some(template) = rows
        .iter()
        .find(|row| Some(row.id.as_str()) == template_id && !embeddings.contains_key(&row.id))
    {
        pending.push(template);
    }
    pending.extend(
        rows.iter()
            .filter(|row| Some(row.id.as_str()) != template_id && !embeddings.contains_key(&row.id))
            .take(limit - pending.len()),
    );
    pending
}

pub(super) fn process_batch(
    rows: &[&db::DinoImage],
    embeddings: &mut HashMap<String, Vec<u8>>,
    mut infer: impl FnMut(&str) -> Result<Option<Vec<u8>>, String>,
    mut save: impl FnMut(&[EmbeddingUpdate]) -> Result<(), String>,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(usize, usize),
) -> Result<DinoBatchStats, String> {
    let mut updates = Vec::new();
    let mut processed = 0;
    progress(0, rows.len());
    for row in rows {
        if cancelled() {
            break;
        }
        let vector = match infer(&row.path) {
            Ok(vector) => vector.unwrap_or_default(),
            Err(error) => {
                save(&updates)?;
                return Err(error);
            }
        };
        updates.push((row.id.clone(), row.modified_at.clone(), vector.clone()));
        embeddings.insert(row.id.clone(), vector);
        processed += 1;
        if updates.len() >= 8 {
            save(&updates)?;
            updates.clear();
        }
        progress(processed, rows.len());
    }
    save(&updates)?;
    Ok(DinoBatchStats {
        processed,
        remaining: 0,
        cancelled: cancelled(),
    })
}

#[derive(Clone, serde::Serialize)]
struct DinoProgress {
    processed: usize,
    total: usize,
    stage: &'static str,
}

struct DinoRunningGuard(tauri::AppHandle);

impl Drop for DinoRunningGuard {
    fn drop(&mut self) {
        let state = self.0.state::<AppState>();
        if let Ok(mut running) = state.dino_running.lock() {
            *running = false;
        }
        clear_cancel(&self.0, CANCEL_TASK);
    }
}

fn emit_progress(app: &tauri::AppHandle, processed: usize, total: usize, stage: &'static str) {
    let _ = app.emit(
        "template-progress",
        DinoProgress {
            processed,
            total,
            stage,
        },
    );
}

fn model_path(app: &tauri::AppHandle) -> PathBuf {
    crate::commands::cache_base(app)
        .join("models")
        .join("dinov2-small")
        .join(MODEL_FILE)
}

pub(super) fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("打开 DINOv2 模型失败：{e}"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("读取 DINOv2 模型失败：{e}"))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn ensure_model(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let path = model_path(app);
    if path.exists() && sha256_file(&path).as_deref() == Ok(MODEL_SHA256) {
        return Ok(path);
    }
    if is_cancelled(app, CANCEL_TASK) {
        return Err("DINOv2 索引已取消，可再次搜索续跑。".into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "无法确定 DINOv2 模型缓存目录。".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("创建 DINOv2 模型目录失败：{e}"))?;
    let tmp = path.with_extension("onnx.tmp");
    let _ = fs::remove_file(&tmp);

    emit_progress(app, 0, MODEL_SIZE, "model");
    let url = format!(
        "https://modelscope.cn/models/Xenova/dinov2-small/resolve/{MODEL_REVISION}/onnx/model_quantized.onnx"
    );
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| format!("初始化 DINOv2 下载失败：{e}"))?;
    let mut response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|e| format!("下载 DINOv2 模型失败：{e}"))?;
    let mut output = File::create(&tmp).map_err(|e| format!("创建模型缓存失败：{e}"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut downloaded = 0usize;
    loop {
        if is_cancelled(app, CANCEL_TASK) {
            let _ = fs::remove_file(&tmp);
            return Err("DINOv2 模型下载已取消，可再次搜索续跑。".into());
        }
        let count = response
            .read(&mut buffer)
            .map_err(|e| format!("读取 DINOv2 模型下载流失败：{e}"))?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|e| format!("写入 DINOv2 模型缓存失败：{e}"))?;
        digest.update(&buffer[..count]);
        downloaded += count;
        if downloaded % (1024 * 1024) < buffer.len() {
            emit_progress(app, downloaded, MODEL_SIZE, "model");
        }
    }
    output
        .sync_all()
        .map_err(|e| format!("刷新 DINOv2 模型缓存失败：{e}"))?;
    let actual = format!("{:x}", digest.finalize());
    if downloaded != MODEL_SIZE || actual != MODEL_SHA256 {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "DINOv2 模型校验失败（{} 字节，SHA-256 {}），请重试。",
            downloaded, actual
        ));
    }
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("替换旧 DINOv2 模型失败：{e}"))?;
    }
    fs::rename(&tmp, &path).map_err(|e| format!("保存 DINOv2 模型失败：{e}"))?;
    Ok(path)
}

pub(super) fn checked_session(path: &Path) -> Result<Session, String> {
    if sha256_file(path)? != MODEL_SHA256 {
        return Err("DINOv2 模型 SHA-256 校验失败，请重新下载正确模型。".into());
    }
    open_session(path)
}

fn open_session(path: &Path) -> Result<Session, String> {
    Session::builder()
        .map_err(|e| format!("初始化 ONNX Runtime 失败：{e}"))?
        .with_intra_threads(4)
        .map_err(|e| format!("配置 ONNX Runtime 线程失败：{e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("优化 DINOv2 模型失败：{e}"))?
        .commit_from_file(path)
        .map_err(|e| format!("加载 DINOv2 模型失败：{e}"))
}

pub(super) fn image_tensor_data(path: &str) -> Result<Option<Vec<f32>>, String> {
    use image_decode::ImageReader;
    let image = match ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|e| e.to_string())
        .and_then(|reader| reader.decode().map_err(|e| e.to_string()))
    {
        Ok(image) => image.to_rgb8(),
        Err(_) => return Ok(None),
    };
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let scale = 256.0f64 / f64::from(width.min(height));
    let resized_width = (f64::from(width) * scale).round().max(224.0) as u32;
    let resized_height = (f64::from(height) * scale).round().max(224.0) as u32;
    let resized = image_decode::imageops::resize(
        &image,
        resized_width,
        resized_height,
        image_decode::imageops::FilterType::CatmullRom,
    );
    let left = (resized_width - INPUT_SIZE as u32) / 2;
    let top = (resized_height - INPUT_SIZE as u32) / 2;
    let crop =
        image_decode::imageops::crop_imm(&resized, left, top, INPUT_SIZE as u32, INPUT_SIZE as u32)
            .to_image();

    let mean = [0.485f32, 0.456, 0.406];
    let std = [0.229f32, 0.224, 0.225];
    let mut tensor = vec![0.0f32; 3 * INPUT_SIZE * INPUT_SIZE];
    for (index, pixel) in crop.pixels().enumerate() {
        for channel in 0..3 {
            tensor[channel * INPUT_SIZE * INPUT_SIZE + index] =
                (f32::from(pixel[channel]) / 255.0 - mean[channel]) / std[channel];
        }
    }
    Ok(Some(tensor))
}

fn quantize_embedding(values: &[f32]) -> Result<Vec<u8>, String> {
    if values.len() != EMBEDDING_DIM {
        return Err(format!(
            "DINOv2 输出维度不符：期望 {EMBEDDING_DIM}，实际 {}。",
            values.len()
        ));
    }
    let norm = values.iter().map(|v| v * v).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return Err("DINOv2 输出了无效的空特征。".into());
    }
    Ok(values
        .iter()
        .map(|v| ((v / norm * 127.0).round().clamp(-127.0, 127.0) as i8) as u8)
        .collect())
}

pub(super) fn embed_image(session: &mut Session, path: &str) -> Result<Option<Vec<u8>>, String> {
    let Some(input) = image_tensor_data(path)? else {
        return Ok(None);
    };
    embed_tensor_data(session, input).map(Some)
}

pub(super) fn embed_tensor_data(session: &mut Session, input: Vec<f32>) -> Result<Vec<u8>, String> {
    let input_name = session
        .inputs
        .first()
        .ok_or_else(|| "DINOv2 模型没有输入节点。".to_string())?
        .name
        .clone();
    let output_name = session
        .outputs
        .iter()
        .find(|output| output.name == "last_hidden_state")
        .or_else(|| session.outputs.first())
        .ok_or_else(|| "DINOv2 模型没有输出节点。".to_string())?
        .name
        .clone();
    let tensor = Tensor::from_array(([1usize, 3, INPUT_SIZE, INPUT_SIZE], input))
        .map_err(|e| format!("准备 DINOv2 输入失败：{e}"))?;
    let outputs = session
        .run(ort::inputs! { input_name.as_str() => tensor })
        .map_err(|e| format!("DINOv2 图片推理失败：{e}"))?;
    let (shape, data) = outputs[output_name.as_str()]
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("读取 DINOv2 特征失败：{e}"))?;
    let dim = shape
        .last()
        .copied()
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    if dim != EMBEDDING_DIM || data.len() % dim != 0 {
        return Err(format!("DINOv2 输出形状不支持：{:?}。", shape.as_ref()));
    }
    let tokens = data.len() / dim;
    let mut pooled = vec![0.0f32; dim];
    for token in data.chunks_exact(dim) {
        for (sum, value) in pooled.iter_mut().zip(token) {
            *sum += *value / tokens as f32;
        }
    }
    quantize_embedding(&pooled)
}

fn cosine_distance(a: &[u8], b: &[u8]) -> Option<u32> {
    if a.len() != EMBEDDING_BYTES || b.len() != EMBEDDING_BYTES {
        return None;
    }
    let (mut dot, mut aa, mut bb) = (0i64, 0i64, 0i64);
    for (&x, &y) in a.iter().zip(b) {
        let x = i64::from(x as i8);
        let y = i64::from(y as i8);
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa == 0 || bb == 0 {
        return None;
    }
    let cosine = dot as f64 / ((aa * bb) as f64).sqrt();
    Some(((1.0 - cosine).clamp(0.0, 2.0) * 100.0).round() as u32)
}

fn knee_threshold(sorted: &[u32]) -> u32 {
    if sorted.len() < 8 {
        return 32;
    }
    let mut best = (0u32, 32u32);
    for pair in sorted.windows(2) {
        let gap = pair[1].saturating_sub(pair[0]);
        if gap > best.0 {
            best = (gap, pair[0]);
        }
    }
    if best.0 < 6 {
        32
    } else {
        best.1.clamp(8, DINO_MAX_DISTANCE)
    }
}

#[tauri::command]
pub async fn find_images_like_template_dino(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    image_id: String,
    batch_size: Option<usize>,
) -> Result<TemplateMatchResult, String> {
    let batch_size = batch_size.unwrap_or(DEFAULT_BATCH_SIZE);
    if batch_size > MAX_BATCH_SIZE {
        return Err(format!("每批最多 {MAX_BATCH_SIZE} 张图片。"));
    }
    let rows = {
        let conn = state.db.lock().map_err_str()?;
        let roots = crate::commands::settings::load_roots(
            &conn,
            crate::commands::settings::IMAGE_SCAN_ROOTS_KEY,
        );
        db::get_dino_images_scoped(&conn, &roots).map_err_str()?
    };
    {
        let mut running = state.dino_running.lock().map_err_str()?;
        if *running {
            return Err("DINOv2 索引已在运行。".into());
        }
        *running = true;
    }
    clear_cancel(&app, CANCEL_TASK);
    let worker_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _running = DinoRunningGuard(worker_app.clone());
        let state = worker_app.state::<AppState>();
        let _index_lock = if batch_size > 0 {
            Some(acquire_index_lock(Path::new(&state.db_path))?)
        } else {
            None
        };
        run_dino_search(&worker_app, rows, &image_id, batch_size)
    })
    .await
    .map_err_str()?;
    result
}

fn run_dino_search(
    app: &tauri::AppHandle,
    rows: Vec<db::DinoImage>,
    image_id: &str,
    batch_size: usize,
) -> Result<TemplateMatchResult, String> {
    let template = rows
        .iter()
        .find(|row| row.id == image_id)
        .ok_or_else(|| "模板图已不在库里或文件无法访问。".to_string())?;
    if !Path::new(&template.path).is_file() {
        return Err("模板图文件无法访问。".into());
    }
    let mut embeddings = {
        let state = app.state::<AppState>();
        let conn = state.db.lock().map_err_str()?;
        load_embeddings(&conn, &rows)?
    };
    let pending = plan_batch(&rows, &embeddings, batch_size, Some(image_id));
    let mut batch_stats = if !pending.is_empty() {
        let path = ensure_model(app)?;
        let mut session = open_session(&path)?;
        process_batch(
            &pending,
            &mut embeddings,
            |path| embed_image(&mut session, path),
            |updates| {
                let state = app.state::<AppState>();
                let conn = state.db.lock().map_err_str()?;
                db::save_dino_embeddings(&conn, updates).map_err_str()
            },
            || is_cancelled(app, CANCEL_TASK),
            |processed, total| emit_progress(app, processed, total, "embeddings"),
        )?
    } else {
        DinoBatchStats {
            processed: 0,
            remaining: 0,
            cancelled: false,
        }
    };
    batch_stats.remaining = rows.len().saturating_sub(embeddings.len());
    let template_vector = embeddings
        .get(image_id)
        .filter(|vector| vector.len() == EMBEDDING_BYTES)
        .ok_or_else(|| {
            if batch_size == 0 {
                "模板图还没有向量，请先运行一批 DINOv2 索引。".to_string()
            } else {
                "DINOv2 未能生成模板特征；已完成的向量已保存。".to_string()
            }
        })?;

    emit_progress(app, 0, rows.len().saturating_sub(1), "search");
    let mut matches = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.id == image_id {
            continue;
        }
        if let Some(distance) = embeddings
            .get(&row.id)
            .and_then(|embedding| cosine_distance(embedding, template_vector))
        {
            if distance <= DINO_MAX_DISTANCE {
                matches.push(super::TemplateMatch {
                    id: row.id.clone(),
                    distance,
                });
            }
        }
        if index % 4096 == 0 {
            emit_progress(app, index, rows.len(), "search");
        }
    }
    matches.sort_by(|a, b| a.distance.cmp(&b.distance).then_with(|| a.id.cmp(&b.id)));
    let suggested = knee_threshold(&matches.iter().map(|hit| hit.distance).collect::<Vec<_>>());
    let indexed = embeddings
        .values()
        .filter(|vector| vector.len() == EMBEDDING_BYTES)
        .count();
    let skipped = embeddings
        .values()
        .filter(|vector| vector.is_empty())
        .count();
    Ok(TemplateMatchResult {
        matches,
        skipped,
        suggested_threshold: suggested,
        algorithm: "dino",
        indexed,
        total: rows.len(),
        batch: Some(batch_stats),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: usize) -> Vec<db::DinoImage> {
        (0..count)
            .map(|index| db::DinoImage {
                id: format!("{index:03}"),
                path: format!("{index:03}"),
                modified_at: Some("v1".into()),
            })
            .collect()
    }

    #[test]
    fn batches_are_bounded_prioritize_template_and_resume_after_failures() {
        let rows = rows(6);
        let mut embeddings = HashMap::new();
        let first = plan_batch(&rows, &embeddings, 3, Some("005"));
        assert_eq!(
            first.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["005", "000", "001"]
        );
        let mut saved = Vec::new();
        let outcome = process_batch(
            &first,
            &mut embeddings,
            |path| {
                Ok(if path == "000" {
                    None
                } else {
                    Some(vec![1; EMBEDDING_BYTES])
                })
            },
            |updates| {
                saved.extend_from_slice(updates);
                Ok(())
            },
            || false,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome.processed, 3);
        assert_eq!(saved.len(), 3);
        assert!(embeddings["000"].is_empty());
        let next = plan_batch(&rows, &embeddings, 3, Some("005"));
        assert_eq!(
            next.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["002", "003", "004"]
        );
        assert!(plan_batch(&rows, &embeddings, 0, Some("003")).is_empty());
    }

    #[test]
    fn cancellation_and_inference_errors_flush_completed_images() {
        use std::cell::Cell;
        let rows = rows(10);
        let mut embeddings = HashMap::new();
        let pending = plan_batch(&rows, &embeddings, 10, None);
        let stop = Cell::new(false);
        let mut saved = Vec::new();
        let result = process_batch(
            &pending,
            &mut embeddings,
            |_| {
                stop.set(true);
                Ok(Some(vec![1; EMBEDDING_BYTES]))
            },
            |updates| {
                saved.extend_from_slice(updates);
                Ok(())
            },
            || stop.get(),
            |_, _| {},
        )
        .unwrap();
        assert!(result.cancelled);
        assert_eq!(result.processed, 1);
        assert_eq!(saved.len(), 1);
        let pending = plan_batch(&rows, &embeddings, 10, None);
        let calls = Cell::new(0);
        let error = process_batch(
            &pending,
            &mut embeddings,
            |_| {
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    Err("inference failed".into())
                } else {
                    Ok(Some(vec![1; EMBEDDING_BYTES]))
                }
            },
            |updates| {
                saved.extend_from_slice(updates);
                Ok(())
            },
            || false,
            |_, _| {},
        )
        .unwrap_err();
        assert_eq!(error, "inference failed");
        assert_eq!(saved.len(), 2);
        assert_eq!(plan_batch(&rows, &embeddings, 10, None).len(), 8);
    }

    #[test]
    fn database_write_failure_is_not_reported_as_success() {
        let rows = rows(2);
        let mut embeddings = HashMap::new();
        let pending = plan_batch(&rows, &embeddings, 2, None);
        let result = process_batch(
            &pending,
            &mut embeddings,
            |_| Ok(Some(vec![1; EMBEDDING_BYTES])),
            |_| Err("disk full".into()),
            || false,
            |_, _| {},
        );
        assert_eq!(result.err().as_deref(), Some("disk full"));
    }

    #[test]
    fn stale_deleted_and_corrupt_cache_entries_do_not_block_resume() {
        let conn = db::setup_test_db();
        for row in rows(3) {
            conn.execute(
                "INSERT INTO images(id,path,filename,file_size,modified_at) VALUES (?1,?2,?1,1,?3)",
                rusqlite::params![row.id, row.path, row.modified_at],
            )
            .unwrap();
        }
        db::save_dino_embeddings(
            &conn,
            &[
                ("000".into(), Some("v1".into()), vec![1; EMBEDDING_BYTES]),
                ("001".into(), Some("v1".into()), vec![]),
                ("002".into(), Some("v1".into()), vec![1]),
            ],
        )
        .unwrap();
        let images = db::get_dino_images_scoped(&conn, &[]).unwrap();
        let loaded = load_embeddings(&conn, &images).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded["001"].is_empty());
        conn.execute("UPDATE images SET modified_at='v2' WHERE id='000'", [])
            .unwrap();
        conn.execute("DELETE FROM images WHERE id='001'", [])
            .unwrap();
        db::save_dino_embeddings(
            &conn,
            &[
                ("000".into(), Some("v1".into()), vec![2; EMBEDDING_BYTES]),
                ("001".into(), Some("v1".into()), vec![2; EMBEDDING_BYTES]),
            ],
        )
        .unwrap();
        let images = db::get_dino_images_scoped(&conn, &[]).unwrap();
        assert!(load_embeddings(&conn, &images).unwrap().is_empty());
        let value: Vec<u8> = conn
            .query_row(
                "SELECT embedding FROM image_dino_embeddings WHERE image_id='000'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(value, vec![1; EMBEDDING_BYTES]);
    }

    #[test]
    fn index_lock_is_exclusive_and_released_when_dropped() {
        let db_path =
            std::env::temp_dir().join(format!("viewman-dino-{}.db", uuid::Uuid::new_v4()));
        let lock = acquire_index_lock(&db_path).unwrap();
        assert!(acquire_index_lock(&db_path).is_err());
        drop(lock);
        drop(acquire_index_lock(&db_path).unwrap());
        let _ = fs::remove_file(db_path.with_extension("dino.lock"));
    }

    #[test]
    fn cosine_distance_orders_equal_and_opposite_vectors() {
        let a = vec![127u8; EMBEDDING_BYTES];
        let same = a.clone();
        let opposite = vec![(-127i8) as u8; EMBEDDING_BYTES];
        assert_eq!(cosine_distance(&a, &same), Some(0));
        assert_eq!(cosine_distance(&a, &opposite), Some(200));
        assert_eq!(cosine_distance(&a, &[0; EMBEDDING_BYTES]), None);
    }

    #[test]
    fn optional_model_smoke_test() {
        let (Ok(model), Ok(image)) = (
            std::env::var("VIEWMAN_DINO_MODEL"),
            std::env::var("VIEWMAN_DINO_IMAGE"),
        ) else {
            return;
        };
        let mut session = open_session(Path::new(&model)).unwrap();
        let embedding = embed_image(&mut session, &image).unwrap().unwrap();
        assert_eq!(embedding.len(), EMBEDDING_BYTES);
        assert!(embedding.iter().any(|value| *value != 0));

        let decoded = image_decode::ImageReader::open(&image)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
            .to_rgb8();
        let (width, height) = decoded.dimensions();
        let resized = image_decode::imageops::resize(
            &decoded,
            (width / 2).max(1),
            (height / 2).max(1),
            image_decode::imageops::FilterType::CatmullRom,
        );
        let variant =
            std::env::temp_dir().join(format!("viewman-dino-{}.jpg", uuid::Uuid::new_v4()));
        image_decode::DynamicImage::ImageRgb8(resized)
            .save(&variant)
            .unwrap();
        let started = std::time::Instant::now();
        let variant_embedding = embed_image(&mut session, variant.to_str().unwrap())
            .unwrap()
            .unwrap();
        eprintln!("DINOv2 单张 CPU 特征耗时：{:?}", started.elapsed());
        let distance = cosine_distance(&embedding, &variant_embedding).unwrap();
        eprintln!("DINOv2 重缩放重编码样本距离：{distance}/200");
        assert!(
            distance <= DINO_MAX_DISTANCE,
            "同一图片的重缩放重编码版本未命中"
        );
        let _ = fs::remove_file(variant);
    }
}
