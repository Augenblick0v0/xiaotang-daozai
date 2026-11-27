# DeepSeek Harness

DeepSeek Harness 可在岛上显示本轮运行状态和完成回复。开启「显示通知正文」后，还可处理普通工具审批与单选、多选、自填题。处理后，决定交回发起该请求的原会话。完成提醒保留未读标记，点击可打开原会话。

## 连接

1. 在岛仔「设置 → 消息提醒 → 本机通知来源」添加来源 `daozai.deepseek-harness`，显示名填 `DeepSeek Harness`。复制该来源的凭据文件路径。
2. 用 Node.js 20 或更新版本创建接入包，并通过 DeepSeek Harness 安装到正在使用的 profile。将下面两个路径替换为本机路径。接入包目录应尚未创建。

   ```powershell
   node ./integrations/deepseek-harness/prepare.mjs 'D:/示例/daozai.deepseek-harness.json' 'D:/示例/岛仔Harness接入'
   dsh plugin --profile web add 'link:D:/示例/岛仔Harness接入'
   ```

3. 重启对应 profile。使用 Harness 桌面客户端时，将 `web` 换成其实际 profile（通常是 `desktop`），并完全退出后重开客户端。打开 Harness 页面后，岛仔上的「回到会话」会在已连接页面中选择原会话。

## 使用

- 点岛上的待处理状态查看请求。审批卡显示工具、目录、原始操作和已有的申请理由。完整操作可见时可选「同意本次」，也可「拒绝」。范围授权和计划审阅继续在 Harness 内处理。
- 回答每道题后点「发送答案」。Harness 已进入延后回答的请求也可在岛上处理。回写时会再次核对原会话仍接受该答案。
- 「交回客户端」恢复 Harness 原有的审批或提问。关闭正文预览、撤回授权或连接中断时，也沿用 Harness 的处理方式。
- 完成回复随本机通知的正文预览设置显示。跳转需要 Harness 页面保持打开，浏览器前置由系统窗口策略决定。

停用时可撤销本机通知来源授权，或执行 `dsh plugin --profile web remove @daozai/deepseek-harness` 后重启对应 profile。岛仔凭据由 Harness 的本机插件读取，界面端只接收回会话操作。

[DeepSeek Harness 开发文档](https://deepseek-harness.github.io/deepseek-harness/en/reference/) · [岛仔本机通知来源接口](notice-provider-v1.md)
