# GhostHand 2.0 · 阶段 1 基线与待实测决策记录

- **仓库基线提交**：`30ef01aad767fd9620dfdf960288a12946cd20a1`
- **主数据库基线**：`PRAGMA user_version = 15`，共 30 张业务表（清单见 [v15-baseline.json](sql/v15-baseline.json)）。
- **HTTP 契约清单**：共 88 条现有 v1 路由及 11 条 2.0 扩展路由（清单见 [api-inventory-v1.json](http/api-inventory-v1.json)）。
- **线协议与 IPC 向量**：见 [v1-vectors.json](wire/v1-vectors.json)、[probe-v1-vectors.json](wire/probe-v1-vectors.json) 与 [helper-jsonrpc-v1.json](ipc/helper-jsonrpc-v1.json)。

## 三项待实测决策（阶段 1 评审要求）

### 1. 受限 JS 引擎选型（`crates/gh-js-host`）
- **现状**：`crates/gh-js-host` 已将引擎隔离在 `JsHostEngine` trait 与 `JsExecutionLimits` 之后，上层 `gh-music` 与 `agent/core` 不直接耦合具体 JS 绑定。
- **候选方案**：优先验证 QuickJS (`rquickjs`) 在 Windows x64 与 Android arm64 NDK 上的构建体积、Promise/定时器行为、运行时中断回调及内存上限。
- **回退方案**：若候选 QuickJS 绑定在目标平台无法稳定中断阻塞脚本或编译失败，保留现有独立子进程/Goja 适配层，不以空实现冒充完成。

### 2. Android ARM64 NDK 构建与模块兼容
- **现状**：原版通过 `scripts/build-android.go` 以 `GOOS=linux GOARCH=arm64 -tags android_agent` 产出独立二进制，并通过抽象 LocalSocket `ghosthand-core` 及 `ghosthand-ipc.json` 与原 Kotlin APK 通信（单帧上限 320 KiB）。
- **待实测项**：确认 `aarch64-linux-android` / `aarch64-unknown-linux-musl` 在 Root 模块（Magisk / KernelSU / APatch）及 SELinux 下的动态库依赖、熄屏唤醒策略和备用 TCP 通道双向认证。
- **回退方案**：Android 真机验证未通过前继续保留 Go Core 产物，Rust Server 向下兼容旧版 Core 协议。

### 3. Windows Launcher 兼容性
- **现状**：阶段 4 先替换 `ghosthand-core.exe`，保留现有 Go 版 `ghosthand-launcher.exe` 以 `run`、`--helper`、`--service` 参数拉起并读取 stdin 服务事件。
- **待实测项**：核对服务控制事件、退出码、崩溃重启退避、命名管道 ACL 与回滚目录布局；Rust Launcher 单独在 Rust Core 稳定后替换。
- **回退方案**：保持 Go Launcher 与 Rust Core、Rust Launcher 与 Go Core 双向可回退，禁止同一批次同时升级 Launcher、Core 和 Helper。

## 回滚边界
- 阶段 1 仅引入独立 Rust Workspace (`Cargo.toml`、`crates/*`)、契约清单 (`contracts/*`) 与测试夹具 (`tests/*`)，不修改 Go 主库版本号（保持 v15），不切断既有 Go 服务流量。
- 阶段 2 前端产物与 Go SPA 静态路由可随旧构建产物整体回退，无数据库降级动作。
