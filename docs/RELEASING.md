# 版本与 GitHub 发版

使用 SemVer：新增功能升次版本（如 `0.1.0 → 0.2.0`），兼容修复升修订版本；不兼容变更单独说明。发布标签固定为 `vX.Y.Z`，已发布的标签和安装包不覆盖，修正通过新版本发布。

## 准备版本

从最新 `master` 创建 `release/vX.Y.Z` 分支，按功能和发布准备分别提交，保留已有提交历史。统一修改五份版本文件：

```powershell
npm run version:set -- 0.2.0
```

命令同步 `package.json`、`package-lock.json`（含根包）、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock` 和 `src-tauri/tauri.conf.json`。在 [更新日志](../CHANGELOG.md) 增加对应版本和日期，再检查：

```powershell
npm ci
npm run version:check -- v0.2.0
npm run test:all
npm run build
npm run tauri build -- --ci
```

Windows CI 固定使用已验证的 Rust 1.96.0，检查版本、更新日志、前端测试和构建、Rust 测试。完整打包在相同工具链的 Windows 上进行，安装器位于 `src-tauri/target/release/bundle/`。检查应用文件版本、MSI/NSIS 内的主程序与运行库，以及提取后命令行索引的实际推理。

## 合并与发布

1. 推送发布分支，创建指向 `master` 的 PR，写明功能、数据兼容性和实际验证结果。
2. CI 通过后合并 PR。在 `master` 上确认合并后的源代码与已验证构建一致。
3. 创建附注标签并推送，禁止强推或重写已发布历史：

   ```powershell
   git tag -a v0.2.0 -m "ViewMan v0.2.0"
   git push origin master
   git push origin v0.2.0
   ```

4. 先创建 GitHub Release 草稿，上传 NSIS `.exe` 安装器、`.msi` 安装器、包含 `viewman.exe` / `dino-index.exe` 与同目录运行库的便携 ZIP，以及所有附件的 `SHA256SUMS.txt`。构建产物保存在被忽略的 `artifacts/vX.Y.Z/`，不提交到 Git。
5. 核对草稿标签、附件与说明后发布为正式 Release，再回读发布状态和远端标签。Release 使用对应更新日志，并注明 Windows x64、ffmpeg/ffprobe 依赖、首次模型下载和升级时的数据兼容性。

可通过 `Get-FileHash -Algorithm SHA256 <文件>` 对照 Release 中的校验清单。升级前退出旧程序；数据库备份应在应用与索引进程退出后进行。需要回退时优先使用原版本备份，数据库恢复使用升级前备份。
