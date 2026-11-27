function refresh() {
    return {status: {state: "idle", label: "等待设备占用状态"}};
}

function deviceRow(label, apps) {
    if (apps.length === 0) return {label, detail: "未检测到占用", state: "idle"};
    const names = Array.from(apps.join("、"));
    const detail = names.length > 80 ? names.slice(0, 79).join("") + "…" : names.join("");
    return {label: `${label}使用中`, detail, state: "running", sensitive: true};
}

function event({event: {devices}}) {
    if (devices === null) {
        return {status: {state: "offline", label: "Windows 设备占用状态不可用"}};
    }
    const devicesWithApps = [["摄像头", devices.camera], ["麦克风", devices.microphone]];
    const items = devicesWithApps.map(([label, apps]) => deviceRow(label, apps));
    const active = devicesWithApps.filter(([, apps]) => apps.length > 0).map(([label]) => label);
    return {
        status: {state: active.length ? "running" : "idle", label: active.length ? "设备使用中" : "未检测到设备占用", items},
        pinned: active.length ? {text: "设备使用中", value: active.join(" / ")} : null
    };
}
