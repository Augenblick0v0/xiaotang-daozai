const GREEN = "#30D158";
const ORANGE = "#FF8A3D";
const LANGUAGES = {zh:"中文", en:"英语", ja:"日语", ko:"韩语"};
const NATIVE = {zh:"中", ja:"日", ko:"한"};

function textNode(text, x, baseline, size, color, align, weight, maxWidth) {
    return {text, at:[x, baseline], size, color, align, weight, max_width:maxWidth};
}

function inputMode(state) {
    const tag = state.language || "";
    const lang = tag.split("-")[0].toLowerCase();
    const layout = LANGUAGES[lang] || tag;
    if (NATIVE[lang]) {
        if (state.mode === "native") return {badge:NATIVE[lang], label:layout + "输入"};
        if (state.mode === "alphanumeric") return {badge:"EN", label:"英文输入"};
        return {badge:null, label:"模式未知"};
    }
    if (lang) return {badge:lang.toUpperCase(), label:layout + "布局"};
    return {badge:null, label:"模式未知"};
}

function lockLabel(on) {
    return on === true ? "已开启" : on === false ? "已关闭" : "未知";
}

function capsIcon(x, y, size, color) {
    return {icon:"caps-lock", rect:[x, y, size, size], fill:color};
}

function details(state, mode) {
    const nodes = [
        {rect:[0, 0, 387, 66], r:13, fill:"$card"},
        {rect:[12, 12, 53, 42], r:9, stroke:"$muted", width:1.4},
        textNode(mode.badge || "—", 38.5, 42, 22, "$text", "center", 700, 49),
        textNode(mode.label, 78, 28, 16, "$text", "left", 650, 298),
        textNode(state.method || state.language || "输入法未报告", 78, 49, 12, "$muted", "left", 450, 298)
    ];
    const keys = [
        {key:"caps", name:"大写锁定", value:state.capsLock},
        {key:"num", name:"数字锁定", value:state.numLock},
        {key:"scroll", name:"滚动锁定", value:state.scrollLock}
    ];
    keys.forEach((key, index) => {
        const x = 131 * index;
        nodes.push({rect:[x, 73, 125, 66], r:11, fill:"$card"});
        const tone = key.value === true ? GREEN : "$muted";
        if (key.key === "caps") nodes.push(capsIcon(x + 10, 85, 16, tone));
        else nodes.push({circle:[x + 17, 93, 3.2], fill:tone});
        nodes.push(textNode(key.name, x + 32, 97, 13, "$text", "left", 550, 85));
        nodes.push(textNode(lockLabel(key.value), x + 12, 125, 16, "$text", "left", 650, 104));
    });
    return {height:139, nodes};
}

function indicators(state, mode, settings) {
    const enabled = key => settings[key] !== "false" && settings[key] !== false;
    const lights = [];
    if (enabled("language") && mode.badge) {
        lights.push({type:"language", label:mode.badge, compact:mode.badge, color:"$text", width:mode.badge.length > 2 ? 31 : 25});
    }
    if (enabled("caps") && state.capsLock === true) {
        lights.push({type:"caps", color:GREEN, width:18});
    }
    const num = settings.num || "off";
    if (typeof state.numLock === "boolean" && (num === "always" || num === (state.numLock ? "on" : "off"))) {
        lights.push({type:"num", label:state.numLock ? "Num 开" : "Num 关", compact:state.numLock ? "N+" : "N−", color:state.numLock ? "$text" : ORANGE, width:43});
    }
    if (enabled("scroll") && state.scrollLock === true) {
        lights.push({type:"scroll", label:"Scr", compact:"S", color:"$text", width:24});
    }
    return lights;
}

function pinned(lights, hasSide) {
    if (!lights.length) return null;
    let width = 0;
    const nodes = [];
    for (const light of lights) {
        const center = width + light.width / 2;
        if (light.type === "caps") nodes.push(capsIcon(center - 9, 2, 18, light.color));
        else {
            if (light.type === "language") nodes.push({rect:[width + 1, 2.5, light.width - 2, 17], r:4, stroke:"$muted", width:1.2});
            nodes.push(textNode(light.label, center, 15.5, 11, light.color, "center", 650, light.width));
        }
        width += light.width + 3;
    }
    const result = {canvas:{width:width - 3, nodes}};
    if (hasSide) {
        const count = lights.length;
        const columns = Math.min(count, 2);
        const cellWidth = 32 / columns;
        const cellHeight = count > 2 ? 11 : 22;
        const side = [];
        lights.forEach((light, index) => {
            const x = (index % columns + 0.5) * cellWidth;
            const y = (Math.floor(index / columns) + 0.5) * cellHeight;
            const size = Math.min(cellWidth - 1, cellHeight - 1, 18);
            if (light.type === "caps") side.push(capsIcon(x - size / 2, y - size / 2, size, light.color));
            else {
                const font = count > 2 || light.compact.length > 2 ? 9 : count === 2 ? 10 : 13;
                side.push(textNode(light.compact, x, y + font * 0.34, font, light.color, "center", 650, cellWidth));
            }
        });
        result.side_canvas = {width:32, nodes:side};
    }
    return result;
}

function refresh(input) {
    const state = input.inputState || {};
    const mode = inputMode(state);
    return {
        canvas:details(state, mode),
        pinned:pinned(indicators(state, mode, input.settings || {}), input.supports_pinned_side_canvas)
    };
}
