# Codex 任务插件

岛仔的「Codex 任务」样例能显示本机 Codex 会话执行、待审批和完成状态。完成后保留未查看数量，点击任务行回到对应的 Codex 桌面会话。

## 连接 Codex

1. 使用支持 `codex.tasks` 的 Windows 岛仔，打开「设置 → 插件 → 已安装 → 开发者工具」。安装 [Codex 任务样例](../../spike/examples/codex-tasks/plugin.json)，启用插件，并授权读取 Codex 任务状态。
2. 在 PowerShell 里生成 Hook 配置。把第一行替换为这个岛仔的程序路径。

   ```powershell
   $island = (Resolve-Path 'D:/你的目录/daozai.exe').Path
   $hookCommand = '"' + $island + '" --codex-task-hook'
   $hookEvents = 'UserPromptSubmit', 'PermissionRequest', 'PreModelRequest', 'Stop', 'Interrupt', 'SessionEnd'
   $hooks = [ordered]@{}
   foreach ($eventName in $hookEvents) {
       $hooks[$eventName] = @(@{hooks = @(@{type = 'command'; command = $hookCommand; timeout = 3})})
   }
   @{hooks = $hooks} | ConvertTo-Json -Depth 8
   ```

3. 将输出写入 Codex 用户目录的 `hooks.json`。通常是 `%USERPROFILE%\.codex\hooks.json`，设置过 `CODEX_HOME` 时使用该目录。已有配置时，将生成的 Hook 分别追加到相同事件的数组中，保留原有配置。重开 Codex，在桌面版「设置 → Hooks」或 CLI 的 `/hooks` 中核对并信任这些条目。[Codex Hooks 文档](https://developers.openai.com/codex/hooks)
4. 在同一台电脑的 Codex 本地会话发起任务。打开岛上的「Codex 任务」，查看状态、常驻提示和任务行跳转。暂时关闭时可撤回岛仔里的读取授权。彻底断开连接时，在 Codex 的 Hooks 设置中停用上述条目。

本机命令 Hook 适用于在本机编排和执行的 Codex 会话。待审批表示 Codex 已发出 `PermissionRequest`。在原客户端完成审批或回答问题。点击任务成功表示 Windows 已将链接交给 Codex，由 Codex 打开该会话。[Codex Hooks 运行范围](https://developers.openai.com/codex/hooks#hooks-with-cloud-orchestration)

## 插件接口

- `owner: "status"` 的 JS 插件同时声明 `status.page` 和 `codex.tasks`。用户授权后，`refresh(input)` 读取 `input.codexTasks`。快照变化时岛仔会安排刷新。
- `connected` 表示宿主收到过最近 24 小时内的本机 Hook 记录。每个任务包含 `id`、`title`、`status`、`updatedAt` 和 `completedAt`。时间是 Unix 毫秒，未观察到 `Stop` 时 `completedAt` 为 `null`。状态为 `running`、`waitingApproval`、`completed` 或 `unknown`。显示名由宿主按任务标识生成。
- 通过 `action` 能力注册可点击的任务行，用户点击后由 `action(input)` 返回 `{openCodexTask: {id}}`。岛仔按当前快照核对标识及授权，再把该会话交给 Codex。快照保留最近八条任务，超过 24 小时的记录失效。
- 完成提醒沿用 `notice` 和岛仔的提醒设置，常驻用 `island.pinned`。若同一轮有其他 Stop Hook 要求 Codex 继续，岛仔会随着后续 Hook 更新状态。

岛仔 Hook 只保存本机线程标识、轮次标识、状态和时间。插件得到用于展示的任务数据，不读取提示词、回复、命令、工作目录或登录凭据。
