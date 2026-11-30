//! 与桌面检索共用推理及检查点逻辑的离线分批索引入口。
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver};
use std::time::Instant;

use super::dino::{
    acquire_index_lock, checked_session, embed_tensor_data, image_tensor_data, process_batch,
    DEFAULT_BATCH_SIZE, MAX_BATCH_SIZE,
};
use crate::{commands::MapErrStr, db};

const USAGE: &str = "dino-index --db <viewman.db> --model <model.onnx> [--batch-size 100] [--batches 1|all] [--status-file <progress.json>] [--stop-file <stop>] [--retry-skipped]";

struct Options {
    db: PathBuf,
    model: PathBuf,
    batch_size: usize,
    batches: Option<usize>,
    status_file: PathBuf,
    stop_file: PathBuf,
    retry_skipped: bool,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut db = None;
    let mut model = None;
    let mut batch_size = DEFAULT_BATCH_SIZE;
    let mut batches = Some(1usize);
    let mut status_file = None;
    let mut stop_file = None;
    let mut retry_skipped = false;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        if flag == "--retry-skipped" {
            retry_skipped = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("缺少 {flag} 的值。\n{USAGE}"))?;
        match flag.as_str() {
            "--db" => db = Some(PathBuf::from(value)),
            "--model" => model = Some(PathBuf::from(value)),
            "--batch-size" => batch_size = value.parse().map_err(|_| "每批数量必须是正整数。")?,
            "--batches" => {
                batches = if value == "all" {
                    None
                } else {
                    Some(value.parse().map_err(|_| "批次数必须是正整数或 all。")?)
                }
            }
            "--status-file" => status_file = Some(PathBuf::from(value)),
            "--stop-file" => stop_file = Some(PathBuf::from(value)),
            _ => return Err(format!("未知参数 {flag}。\n{USAGE}")),
        }
    }
    if batch_size == 0 || batch_size > MAX_BATCH_SIZE || batches == Some(0) {
        return Err(format!(
            "每批数量须在 1–{MAX_BATCH_SIZE} 之间，批次数须大于零。"
        ));
    }
    let db = db.ok_or_else(|| USAGE.to_string())?;
    let model = model.ok_or_else(|| USAGE.to_string())?;
    let status_file = status_file.unwrap_or_else(|| db.with_file_name("dino-index-progress.json"));
    let stop_file = stop_file.unwrap_or_else(|| status_file.with_extension("stop"));
    Ok(Options {
        db,
        model,
        batch_size,
        batches,
        status_file,
        stop_file,
        retry_skipped,
    })
}

#[derive(Clone, Default, serde::Serialize)]
struct BatchTimings {
    query_ms: u64,
    model_load_ms: u64,
    preprocess_ms: u64,
    inference_ms: u64,
    input_wait_ms: u64,
    checkpoint_ms: u64,
    statistics_ms: u64,
    batch_wall_ms: u64,
    slowest_image_ms: u64,
    slowest_image_id: Option<String>,
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

struct PreparedImage {
    id: String,
    path: String,
    input: Result<Option<Vec<f32>>, String>,
    preprocess_ms: u64,
}

/// 只预取一张张量；提前结束时先关接收端，再等待生产线程，避免满队列死锁。
fn with_preprocessed_images<T>(
    rows: &[db::DinoImage],
    mut prepare: impl FnMut(&str) -> Result<Option<Vec<f32>>, String> + Send,
    consume: impl FnOnce(&Receiver<PreparedImage>) -> Result<T, String>,
) -> Result<T, String> {
    std::thread::scope(|scope| {
        let (sender, receiver) = sync_channel(1);
        let producer = std::thread::Builder::new()
            .name("dino-preprocess".into())
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, move || {
                for row in rows {
                    let started = Instant::now();
                    let input = prepare(&row.path);
                    let image = PreparedImage {
                        id: row.id.clone(),
                        path: row.path.clone(),
                        input,
                        preprocess_ms: elapsed_ms(started),
                    };
                    if sender.send(image).is_err() {
                        break;
                    }
                }
            })
            .map_err_str()?;
        let result = consume(&receiver);
        drop(receiver);
        producer
            .join()
            .map_err(|_| "图片预处理线程异常退出。".to_string())?;
        result
    })
}

/// 到达主键末尾后再查一次低位缺失项，补上运行期间新增或失效的记录。
fn next_pending_batch(
    conn: &rusqlite::Connection,
    roots: &[String],
    cursor: &mut Option<String>,
    limit: usize,
) -> Result<Vec<db::DinoImage>, String> {
    let mut rows =
        db::get_pending_dino_batch(conn, roots, cursor.as_deref(), limit).map_err_str()?;
    if rows.is_empty() && cursor.is_some() {
        *cursor = None;
        rows = db::get_pending_dino_batch(conn, roots, None, limit).map_err_str()?;
    }
    Ok(rows)
}

#[derive(serde::Serialize)]
struct Status {
    phase: &'static str,
    pid: u32,
    batch: usize,
    batch_size: usize,
    processed: usize,
    batch_total: usize,
    indexed: usize,
    skipped: usize,
    remaining: usize,
    total: usize,
    elapsed_seconds: u64,
    session_processed: usize,
    timings: BatchTimings,
    updated_at: String,
    error: Option<String>,
}

impl Status {
    fn apply_counts(&mut self, counts: db::DinoIndexCounts) {
        self.total = counts.total;
        self.indexed = counts.indexed;
        self.skipped = counts.skipped;
        self.remaining = self.total.saturating_sub(self.indexed + self.skipped);
        if self.phase == "paused" && self.remaining == 0 {
            self.phase = "completed";
        } else if self.phase == "completed" && self.remaining > 0 {
            self.phase = "paused";
        }
    }
}

fn write_status(path: &Path, status: &mut Status, started: Instant) -> Result<(), String> {
    status.elapsed_seconds = started.elapsed().as_secs();
    status.updated_at = chrono::Utc::now().to_rfc3339();
    let content = serde_json::to_vec_pretty(status).map_err_str()?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, content).map_err_str()?;
    std::fs::rename(&tmp, path).map_err_str()
}

/// 每批保存后继续下一批；停止文件可在单张推理结束后中断，断点保存在向量表中。
pub fn run_dino_index_cli(args: Vec<String>) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let options = parse_options(&args)?;
    if !options.db.is_file() {
        return Err("数据库文件不存在，拒绝创建空库。".into());
    }
    let db_path = options.db.canonicalize().map_err_str()?;
    let _index_lock = acquire_index_lock(&db_path)?;
    let started = Instant::now();
    let mut status = Status {
        phase: "starting",
        pid: std::process::id(),
        batch: 0,
        batch_size: options.batch_size,
        processed: 0,
        batch_total: 0,
        indexed: 0,
        skipped: 0,
        remaining: 0,
        total: 0,
        elapsed_seconds: 0,
        session_processed: 0,
        timings: BatchTimings::default(),
        updated_at: String::new(),
        error: None,
    };
    write_status(&options.status_file, &mut status, started)?;
    let result = (|| -> Result<(), String> {
        let conn = db::init_db(&db_path.to_string_lossy()).map_err_str()?;
        if options.retry_skipped {
            conn.execute(
                "DELETE FROM image_dino_embeddings WHERE length(embedding) = 0",
                [],
            )
            .map_err_str()?;
        }
        let mut session = None;
        let mut roots = crate::commands::settings::load_roots(
            &conn,
            crate::commands::settings::IMAGE_SCAN_ROOTS_KEY,
        );
        status.apply_counts(db::get_dino_index_counts(&conn, &roots).map_err_str()?);
        let mut counts_refreshed = Instant::now();
        let mut cursor = None;
        loop {
            if options.stop_file.exists() {
                status.phase = "stopped";
                break;
            }
            if options.batches.is_some_and(|limit| status.batch >= limit) {
                status.phase = "paused";
                break;
            }
            let batch_started = Instant::now();
            let mut initial_timings = BatchTimings::default();
            let latest_roots = crate::commands::settings::load_roots(
                &conn,
                crate::commands::settings::IMAGE_SCAN_ROOTS_KEY,
            );
            if latest_roots != roots || counts_refreshed.elapsed().as_secs() >= 60 {
                let started = Instant::now();
                if latest_roots != roots {
                    cursor = None;
                    roots = latest_roots;
                }
                status.apply_counts(db::get_dino_index_counts(&conn, &roots).map_err_str()?);
                counts_refreshed = Instant::now();
                initial_timings.statistics_ms += elapsed_ms(started);
            }
            let query_started = Instant::now();
            let pending = next_pending_batch(&conn, &roots, &mut cursor, options.batch_size)?;
            initial_timings.query_ms = elapsed_ms(query_started);
            if pending.is_empty() {
                status.phase = "completed";
                break;
            }
            if session.is_none() {
                let started = Instant::now();
                session = Some(checked_session(&options.model)?);
                initial_timings.model_load_ms = elapsed_ms(started);
            }
            status.batch += 1;
            status.phase = "running";
            let mut last_status = Instant::now();
            let mut status_error = None;
            let previous_processed = status.session_processed;
            let timings = RefCell::new(initial_timings);
            let row_refs: Vec<_> = pending.iter().collect();
            let mut embeddings = HashMap::with_capacity(pending.len());
            let model = session.as_mut().ok_or("DINOv2 模型未加载。")?;
            let outcome = with_preprocessed_images(&pending, image_tensor_data, |receiver| {
                process_batch(
                    &row_refs,
                    &mut embeddings,
                    |path| {
                        let wait_started = Instant::now();
                        let prepared = receiver
                            .recv()
                            .map_err(|_| "图片预处理队列意外中断。".to_string())?;
                        let waited = elapsed_ms(wait_started);
                        if prepared.path != path {
                            return Err("图片预处理顺序不一致。".into());
                        }
                        let inference_started = Instant::now();
                        let result = match prepared.input {
                            Ok(Some(input)) => embed_tensor_data(model, input).map(Some),
                            Ok(None) => Ok(None),
                            Err(error) => Err(error),
                        };
                        let inference_ms = elapsed_ms(inference_started);
                        let mut timing = timings.borrow_mut();
                        timing.preprocess_ms += prepared.preprocess_ms;
                        timing.inference_ms += inference_ms;
                        timing.input_wait_ms += waited;
                        let image_ms = prepared.preprocess_ms + inference_ms;
                        if image_ms >= timing.slowest_image_ms {
                            timing.slowest_image_ms = image_ms;
                            timing.slowest_image_id = Some(prepared.id);
                        }
                        result
                    },
                    |updates| {
                        let checkpoint_started = Instant::now();
                        let result = db::save_dino_embeddings(&conn, updates).map_err_str();
                        timings.borrow_mut().checkpoint_ms += elapsed_ms(checkpoint_started);
                        result
                    },
                    || options.stop_file.exists(),
                    |processed, total| {
                        status.processed = processed;
                        status.batch_total = total;
                        status.session_processed = previous_processed + processed;
                        if processed == 0 || last_status.elapsed().as_secs() >= 2 {
                            status.timings = timings.borrow().clone();
                            status.timings.batch_wall_ms = elapsed_ms(batch_started);
                            if let Err(error) =
                                write_status(&options.status_file, &mut status, started)
                            {
                                status_error = Some(error);
                            }
                            last_status = Instant::now();
                        }
                    },
                )
            })?;
            if let Some(error) = status_error {
                return Err(error);
            }
            let ids: Vec<_> = pending
                .iter()
                .take(outcome.processed)
                .map(|row| row.id.as_str())
                .collect();
            let statistics_started = Instant::now();
            let persisted = db::get_dino_batch_counts(&conn, &roots, &ids).map_err_str()?;
            status.indexed += persisted.indexed;
            status.skipped += persisted.skipped;
            status.remaining = status.total.saturating_sub(status.indexed + status.skipped);
            if persisted.total != outcome.processed || counts_refreshed.elapsed().as_secs() >= 60 {
                status.apply_counts(db::get_dino_index_counts(&conn, &roots).map_err_str()?);
                counts_refreshed = Instant::now();
            }
            if let Some(last) = outcome
                .processed
                .checked_sub(1)
                .and_then(|index| pending.get(index))
            {
                cursor = Some(last.id.clone());
            }
            status.timings = timings.into_inner();
            status.timings.statistics_ms += elapsed_ms(statistics_started);
            status.timings.batch_wall_ms = elapsed_ms(batch_started);
            status.phase = if outcome.cancelled {
                "stopped"
            } else {
                "batch_complete"
            };
            write_status(&options.status_file, &mut status, started)?;
            println!("{}", serde_json::to_string(&status).map_err_str()?);
            if outcome.cancelled {
                break;
            }
        }
        status.apply_counts(db::get_dino_index_counts(&conn, &roots).map_err_str()?);
        write_status(&options.status_file, &mut status, started)?;
        println!("{}", serde_json::to_string(&status).map_err_str()?);
        Ok(())
    })();
    if let Err(error) = &result {
        status.phase = "failed";
        status.error = Some(error.clone());
        let _ = write_status(&options.status_file, &mut status, started);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_limited_batch_reports_completion_and_preserves_explicit_stop() {
        let mut status = Status {
            phase: "paused",
            pid: 0,
            batch: 1,
            batch_size: 100,
            processed: 100,
            batch_total: 100,
            indexed: 0,
            skipped: 0,
            remaining: 0,
            total: 100,
            elapsed_seconds: 0,
            session_processed: 100,
            timings: BatchTimings::default(),
            updated_at: String::new(),
            error: None,
        };
        status.apply_counts(db::DinoIndexCounts {
            total: 100,
            indexed: 99,
            skipped: 1,
        });
        assert_eq!(status.phase, "completed");
        status.apply_counts(db::DinoIndexCounts {
            total: 101,
            indexed: 99,
            skipped: 1,
        });
        assert_eq!(status.phase, "paused");
        assert_eq!(status.remaining, 1);
        status.phase = "stopped";
        status.apply_counts(db::DinoIndexCounts {
            total: 100,
            indexed: 99,
            skipped: 1,
        });
        assert_eq!(status.phase, "stopped");
    }

    #[test]
    fn cursor_wraps_to_concurrent_low_id_insertions_and_invalidated_images() {
        let conn = db::setup_test_db();
        for id in ["001", "002", "003"] {
            conn.execute(
                "INSERT INTO images(id,path,filename,file_size) VALUES (?1,?1,?1,1)",
                [id],
            )
            .unwrap();
        }
        db::save_dino_embeddings(
            &conn,
            &[
                ("001".into(), None, vec![1; db::DINO_EMBEDDING_BYTES]),
                ("002".into(), None, vec![]),
            ],
        )
        .unwrap();
        let mut cursor = Some("002".to_string());
        let pending = next_pending_batch(&conn, &[], &mut cursor, 2).unwrap();
        assert_eq!(pending[0].id, "003");
        db::save_dino_embeddings(
            &conn,
            &[("003".into(), None, vec![1; db::DINO_EMBEDDING_BYTES])],
        )
        .unwrap();
        cursor = Some("003".into());
        conn.execute(
            "INSERT INTO images(id,path,filename,file_size) VALUES ('000','000','000',1)",
            [],
        )
        .unwrap();
        conn.execute("UPDATE images SET modified_at='changed' WHERE id='001'", [])
            .unwrap();
        let wrapped = next_pending_batch(&conn, &[], &mut cursor, 2).unwrap();
        assert!(cursor.is_none());
        assert_eq!(
            wrapped
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["000", "001"]
        );
    }

    fn prefetch_rows(count: usize) -> Vec<db::DinoImage> {
        (0..count)
            .map(|index| db::DinoImage {
                id: index.to_string(),
                path: index.to_string(),
                modified_at: None,
            })
            .collect()
    }

    #[test]
    fn prefetch_keeps_order_and_terminates_early_with_a_bounded_queue() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let rows = prefetch_rows(100);
        let count = Arc::new(AtomicUsize::new(0));
        let producer_count = count.clone();
        let result = with_preprocessed_images(
            &rows,
            move |path| {
                producer_count.fetch_add(1, Ordering::SeqCst);
                Ok(Some(vec![path.parse::<f32>().unwrap()]))
            },
            |receiver| {
                for expected in 0..2 {
                    let image = receiver.recv().unwrap();
                    assert_eq!(image.id, expected.to_string());
                    assert_eq!(image.input.unwrap().unwrap(), vec![expected as f32]);
                }
                Ok(2)
            },
        )
        .unwrap();
        assert_eq!(result, 2);
        assert!((2..=4).contains(&count.load(Ordering::SeqCst)));
    }

    #[test]
    fn prefetch_propagates_decode_errors_and_handles_empty_batches() {
        let rows = prefetch_rows(100);
        let error = with_preprocessed_images(
            &rows,
            |_| Err("decode failed".into()),
            |receiver| receiver.recv().unwrap().input.map(|_| ()),
        )
        .unwrap_err();
        assert_eq!(error, "decode failed");
        with_preprocessed_images(
            &[],
            |_| unreachable!(),
            |receiver| {
                assert!(receiver.recv().is_err());
                Ok(())
            },
        )
        .unwrap();
    }

    fn args(extra: &[&str]) -> Vec<String> {
        [
            vec!["--db", "library.db", "--model", "model.onnx"],
            extra.to_vec(),
        ]
        .concat()
        .into_iter()
        .map(str::to_owned)
        .collect()
    }

    #[test]
    fn defaults_to_one_bounded_batch_and_requires_explicit_all() {
        let defaults = parse_options(&args(&[])).unwrap();
        assert_eq!(defaults.batch_size, 100);
        assert_eq!(defaults.batches, Some(1));
        assert_eq!(
            parse_options(&args(&["--batches", "all"])).unwrap().batches,
            None
        );
        for invalid in [
            vec!["--batch-size", "0"],
            vec!["--batch-size", "1001"],
            vec!["--batches", "0"],
        ] {
            assert!(parse_options(&args(&invalid)).is_err());
        }
    }
}
