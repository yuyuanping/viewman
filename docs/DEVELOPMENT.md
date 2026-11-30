# 开发与构建

## 环境要求

- **Node.js**：建议 LTS（Vite 6 / Tailwind 4 要求 Node ≥ 18）。
- **Rust**：已验证的工具链为 **1.96.0**（`edition = "2021"`），Windows CI 同样固定此版本。`ort-sys 2.0.0-rc.10` 的运行库复制逻辑依赖旧版 Cargo 目录布局，Rust 1.100.1 下会构建失败；升级工具链前应先验证 ONNX 依赖。Tauri 2 首次编译较慢。
- **系统**：Windows 桌面端为主（PotPlayer 检测、注册表查找走 `winreg`）。
- **ffmpeg / ffprobe**：需在系统 `PATH` 中。应用通过命令行调用，用于元数据探测、缩略图抽帧、HEVC 转码、动图检测。可用 `check_ffprobe` 命令验证可见性。
- Windows release 版（GUI 子系统）调用 ffmpeg 时会闪黑窗，已由 `scanner::hidden_command` 的 `CREATE_NO_WINDOW` 屏蔽，无需用户处理。

## 安装

```bash
npm install
```

前端依赖在 `package.json`，Rust 依赖在 `src-tauri/Cargo.toml`（`rusqlite` 带 `bundled` 特性，无需系统 SQLite）。

## 开发模式

```bash
npm run tauri dev
```

自动起 Vite（`localhost:1420`）+ Rust 增量编译，热更新前端。`beforeDevCommand` 即 `npm run dev`。

> 开发构建不生成调试符号（`Cargo.toml` 中 `[profile.dev] debug = 0`），避免 debug 目录膨胀到数 GB。

## 构建与打包

```bash
npm run tauri build
```

先跑 `npm run build`（`tsc -b && vite build` → `dist/`），再 Rust release 编译并打安装包。产物在 `src-tauri/target/release/bundle/`，Windows 下含 `.msi` / `.exe` 安装器。

`tauri.conf.json` 关键项：`identifier = com.viewman.app`、窗口 1280×800、`bundle.targets = "all"`、图标 `icons/icon.ico`。

NSIS 安装器通过 `src-tauri/nsis/hooks.nsh` 从编译产物目录携带 `DirectML.dll`，卸载时清理；MSI 由 Tauri 自动收集同目录 DLL。仅更新安装器配置时可用 `npm run tauri bundle -- --ci` 重新打包已构建的程序。

## 测试

```bash
# 前端纯逻辑单元测试（node --test）
npm run test

# Rust 单元测试
npm run test:cargo

# 全部
npm run test:all
```

- 前端：`src/*.test.mjs` 与 `src/hooks/*.test.mjs`，覆盖布局算法、检测缓存口径、扫描合并、范围选择、目录树、网格窗口、日志等纯逻辑。`package.json` 的 `test` script 显式列出全部测试文件。
- Rust：`#[cfg(test)]` 内联在各模块（`db.rs` 的迁移/事务/回滚、`commands/thumbnails.rs` 的孤儿恢复等）。

建议改完对应模块先跑该模块测试，再跑全量。

## DINOv2 分批索引

模板匹配面板里的 DINOv2 默认每次最多补算 100 张（包含尚未索引的模板），可选 25 / 100 / 500 / 1000 张。「继续下一批」跳过已完成的向量；「只搜已有索引」不补算图片，可在后台索引运行时查看当前结果。索引不完整时面板会显示待处理数量，当前无匹配不代表全库无匹配。

也可以使用不打开窗口的专用索引程序，按图片库扫描范围串行跑批：

```powershell
cargo build --manifest-path src-tauri/Cargo.toml --release --bin dino-index
./src-tauri/target/release/dino-index.exe --db "$env:APPDATA/com.viewman.app/viewman.db" --model "D:/viewman_cache/models/dinov2-small/dinov2-small-quantized.onnx" --batch-size 100 --batches all --status-file "D:/viewman_cache/dino-index-progress.json" --stop-file "D:/viewman_cache/dino-index.stop"
```

- `--model` 指向已经下载的模型，启动时核验 SHA-256。上例缓存路径须与应用的缓存目录设置一致。
- 不指定 `--batches all` 时默认只跑一批；`--batches 3` 表示最多三批。每 8 张和批末事务保存，停止、错误退出或重启后重跑相同命令即可续跑。
- JSON 状态文件包含进程号、本批进度、最近批次完成时从数据库回读的索引/跳过/待处理数量；标准输出每批追加一条 JSON 日志。完成状态为 `completed`，限批结束为 `paused`，主动停止为 `stopped`，错误为 `failed`。
- 创建 `--stop-file` 对应的空文件即可在当前图片推理结束后保存并停止；再次启动前删除该停止文件。
- 无法读取/解码的图片会保存空向量标记，避免每批卡在同一张图。文件修改或移动后标记自动失效；盘符恢复、修复解码问题后可加 `--retry-skipped` 重试这些图片。
- 桌面端和命令行共享系统文件锁，同一图库只运行一个向量生成任务；锁在进程退出时自动释放。
- 命令行通过主键游标只取本批缺失图片；游标到末尾时回查低位新增或失效项。批末仅核对本批已提交记录，全库汇总约每分钟在批次边界校准一次，退出前再次校准。
- 单个预处理线程使用容量为 1 的队列预取下一张张量，与 ONNX 推理重叠；模型、缩放/裁剪和归一化参数沿用原实现，已有向量兼容。
- `timings` 记录本批查询、模型加载、解码缩放、推理、等待输入、检查点写入、统计和总耗时（毫秒），以及最慢图片 id；预处理与推理重叠，两项耗时不可直接相加当作总耗时。`session_processed` 是本进程实际处理数量，用于重启后的速度估算。

## 图标生成

```bash
node scripts/gen-icon.cjs
```

由 `app-icon.png` 生成各平台图标到 `src-tauri/icons/`。

## 数据目录与产物

应用运行时数据位于系统应用数据目录（Windows `%APPDATA%/com.viewman.app`）：

- `viewman.db` / `viewman.db-wal` / `viewman.db-shm` — SQLite 库及 WAL。
- `thumbnails/` — 视频/图片缩略图缓存（文件名按 id 命名）。
- `transcoded/` — HEVC → H.264 转码缓存（供 WebView2 播放）。
- `duplicate-cache.json` / `similar-cache.json` / `video-duplicate-cache.json` — 检测结果落盘。

库文件路径可在应用内通过 `db_file_path` 命令取到；需要手动备份/恢复时定位用。
