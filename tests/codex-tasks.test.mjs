import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import vm from "node:vm";
import test from "node:test";

const script = readFileSync(new URL("../spike/examples/codex-tasks/main.js", import.meta.url), "utf8");
const {refresh, action} = vm.runInNewContext(script + "\n({refresh, action})");
const id = "0123456789abcdef0123456789abcdef";
const otherId = "abcdef0123456789abcdef0123456789";
const task = (id, status, completedAt = null) => ({
    id, title: "Codex 会话 " + id.slice(0, 5), status, updatedAt: 101, completedAt
});
const snapshot = (...tasks) => ({connected: true, tasks});

test("未授权和已授权但未接入用不同提示", () => {
    assert.equal(refresh({}).status.label, "尚未授权");
    assert.equal(refresh({codexTasks: {connected: false, tasks: []}}).status.label, "暂无 Codex 状态");
});

test("同一轮完成提示只生成一次，常驻未读保留至点击", () => {
    const initial = refresh({codexTasks: snapshot(task(id, "running"))});
    assert.equal(initial.pinned.value, "1 执行中");
    assert.equal(initial.notice, null);
    const completed = snapshot(task(id, "completed", 101));
    const first = refresh({codexTasks: completed, storage: initial.storage});
    assert.equal(first.notice.id, id + "-101");
    assert.equal(first.pinned.value, "1 未查看");
    const repeat = refresh({codexTasks: completed, storage: first.storage});
    assert.equal(repeat.notice, null);
    assert.equal(repeat.pinned.value, "1 未查看");
    const opened = action({codexTasks: completed, storage: repeat.storage, action: {id: "open-" + id}});
    assert.equal(opened.openCodexTask.id, id);
    assert.equal(opened.pinned, null);
});

test("打开的标识与所点任务绑定，未知目标不会跳转", () => {
    const codexTasks = snapshot(task(id, "waitingApproval"), task(otherId, "completed", 101));
    const initial = refresh({codexTasks});
    assert.equal(initial.status.items[0].detail, "待审批 · 回 Codex 处理");
    assert.equal(initial.notice, null);
    assert.equal(initial.pinned.value, "1 待审批");
    const opened = action({codexTasks, storage: initial.storage, action: {id: initial.status.items[1].action}});
    assert.equal(opened.openCodexTask.id, otherId);
    assert.equal(opened.storage.read[otherId], 101);
    assert.equal(action({codexTasks, action: {id: "open-unknown"}}).openCodexTask, undefined);
});
