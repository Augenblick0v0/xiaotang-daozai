const states = {
    running: ["执行中", "running"],
    waitingApproval: ["待审批 · 回 Codex 处理", "paused"],
    completed: ["已完成", "succeeded"],
    unknown: ["状态未知", "idle"]
};

function render(input, opened) {
    const snapshot = input.codexTasks;
    if (!snapshot?.connected) {
        return {
            status: snapshot
                ? {state: "offline", label: "暂无 Codex 状态", note: "在 Codex 启用岛仔 Hooks，然后运行一轮任务。"}
                : {state: "idle", label: "尚未授权", note: "在已安装插件中授权读取 Codex 任务状态。"}
        };
    }

    const tasks = snapshot.tasks;
    const previous = input.storage;
    const read = {};
    const completions = {};
    let unread = 0;
    const newCompletions = [];
    for (const task of tasks) {
        if (task.completedAt === null) continue;
        completions[task.id] = task.completedAt;
        if (opened === task.id || previous?.read?.[task.id] === task.completedAt) {
            read[task.id] = task.completedAt;
        } else {
            unread++;
            if (previous && previous.completions?.[task.id] !== task.completedAt) newCompletions.push(task);
        }
    }
    const approval = tasks.filter(task => task.status === "waitingApproval").length;
    const running = tasks.filter(task => task.status === "running").length;
    const badge = approval ? approval + " 待审批" : unread ? unread + " 未查看" : running ? running + " 执行中" : null;
    const items = tasks.map(task => {
        const [detail, state] = states[task.status] ?? states.unknown;
        return {label: task.title, detail, state, action: "open-" + task.id};
    });
    const newest = newCompletions[0];
    return {
        status: {
            state: approval ? "paused" : running ? "running" : unread ? "succeeded" : "idle",
            label: badge ?? "最近任务",
            items,
            note: items.length ? "点击任务回到 Codex 会话。" : "暂无任务。"
        },
        pinned: badge ? {text: "Codex", value: badge, icon: "clock"} : null,
        storage: {read, completions},
        notice: newest ? {
            id: newest.id + "-" + newest.completedAt,
            title: "Codex 任务完成",
            body: newCompletions.length === 1 ? newest.title + " · 在岛上查看最近任务" : newCompletions.length + " 条任务已完成"
        } : null
    };
}

function refresh(input) {
    return render(input);
}

function action(input) {
    const id = input.action.id.startsWith("open-") ? input.action.id.slice(5) : "";
    if (!input.codexTasks?.tasks.some(task => task.id === id)) return render(input);
    return {...render(input, id), openCodexTask: {id}};
}
