# UserBank CLI 0.5

这是独立维护的本地 Rust 命令、共享存储内核、Hook 和按需 Skill。沿用 `userbank-memory` 命令名和 0.4 的 Markdown 格式，在此目录独立重写。现有 `engine/`、原桌面应用和旧服务不受这里的构建影响。此入口没有网络服务或 MCP。

## 独立构建

需要 Rust 1.89 或更高版本及平台 C/C++ 编译器。SQLite 随依赖编译。进入 `userbank-core/cli` 后执行。

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked --release
./target/release/userbank-memory --version
./target/release/userbank-memory memory help
```

Windows 可执行文件带 `.exe` 后缀。运行时无需 Rust、Node、桌面进程或旧版程序。测试只用临时目录和合成数据。不要把真实库用作测试夹具。

## 接口

- 终端可用 `memory prime`、`context`、`goals`、`search`、`read`、`overview` 和 `propose`。查询只返回已确认的共享版本。项目查询增加 `--scope project`，实际工作目录须唯一匹配已授权项目。个人、项目和旧资料库不会自动互通。
- `write`、`update` 和 `forget` 从标准输入读取 JSON，要求明确的 scope 和 request_id。修改和遗忘须先读取当前 revision 并作为 base 传入。同一请求重试使用相同标识。旧建议仍待本人审批。详见 [Skill](skill/SKILL.md)。
- `memory hook codex|claude|agy` 处理客户端的开场、提交输入和完成事件。仅从正常结束的主对话提取进度。交接留在本机，按授权项目和任务隔离，24 小时过期。设置 `AGENTOS_MEMORY_DISABLED=1` 停用自动交接。
- 默认使用本机 `~/.userbank`。测试必须显式指定独立绝对路径 `AGENTOS_MEMORY_HOME`。不要把库、配置或模型凭据分发给应用用户。

## AgentOS 消费方式

AgentOS 构建时核对本目录的版本与文件清单，用同一份本地 Rust 库构建 CLI 和独立桌面适配器。CLI 不依赖 AgentOS 源码。旧 SQLite、来源、审批和桌面权限接口由 AgentOS 单独维护，终端无法调用这些管理接口。

修改命令或 Skill 后先运行这里的测试，再在 AgentOS 仓库对指定的 UserBank Core 版本执行 `npm run memory:pin` 和 `npm run test:memory`。未经更新的锁文件会阻止打包。发布 AgentOS 前应先让对应 Core 版本可从构建环境读取。安装包内只附带可执行文件、Skill、指南和许可。
