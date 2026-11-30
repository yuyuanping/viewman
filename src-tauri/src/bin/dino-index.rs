fn main() {
    let args = std::env::args().skip(1).collect();
    // Windows 控制台主线程默认约 1 MB；ONNX 初始化需要更大的栈。
    let result = std::thread::Builder::new()
        .name("dino-index".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || viewman_lib::run_dino_index_cli(args))
        .map_err(|error| format!("创建索引线程失败：{error}"))
        .and_then(|worker| worker.join().map_err(|_| "索引线程异常退出。".to_string()))
        .and_then(|result| result);
    if let Err(error) = result {
        eprintln!("DINOv2 索引失败：{error}");
        std::process::exit(1);
    }
}
