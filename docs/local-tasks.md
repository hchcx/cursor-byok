# Rust 本地 Task

本地 Task 默认关闭。有需要时，在启动 BYOK 的进程环境中设置 `CURSOR_BYOK_LOCAL_TASK_WORKERS` 为 `1` 到 `8` 的整数，例如在 PowerShell 中设置：

```powershell
$env:CURSOR_BYOK_LOCAL_TASK_WORKERS = "2"
```

值为 `2` 时，每个 BYOK 服务进程允许两个本地 Task 同时调用模型，另有两个等待名额。未设置、设为 `0` 或值无效时，全部 Task 保持原有 Cursor 执行方式。环境变量只对继承它的进程生效，改完后需要从该环境重新启动 BYOK。配置仅作用于 Multitask 模式，且不覆盖禁用子代理的设置。

在已启用的 Multitask 会话中，模型可以给 `Task` 指定 `executor: "local"`，同时省略 `run_in_background` 或设为 `false`。它会在 Rust 服务中用已有配置的模型分析传入文本，完成后结果回到当前工具轮次。任务不能自行读工作区、调用工具、运行命令、启动下级任务，也不支持附件或 `resume`。需要文件或工具的 Task 请继续使用默认 Cursor 执行器。

本地 Task 的排队和执行共用 180 秒上限。名额已满时会返回明确的失败结果。取消单个本地 Task 会结束该任务；父轮次被替换或中止时，清理所拥有的任务，不把迟到结果交给新轮次。没有新增任务数据库、自动重试或外部 CLI 接入。
