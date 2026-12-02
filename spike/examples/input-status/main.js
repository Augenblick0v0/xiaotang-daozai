const GREEN = "#30D158";
const ORANGE = "#FF8A3D";

function modeLabel(state) {
    const lang = (state.language || "").split("-")[0].toLowerCase();
    const native = {zh:"中", ja:"日", ko:"한"}[lang];
    if (native) {
        if (state.mode === "native") return native;
        if (state.mode === "alphanumeric") return "英";
        return null;
    }
    if (lang === "en") return "英";
    return /^[a-z]{2,3}$/.test(lang) && lang !== "und" ? lang.toUpperCase() : null;
}

function lightsFor(state, settings) {
    const lights = [];
    const enabled = key => settings[key] !== "false" && settings[key] !== false;
    const mode = modeLabel(state);
    if (enabled("language")) lights.push({label:mode || "—", muted:!mode, width:mode && mode.length > 2 ? 30 : 20});
    if (enabled("caps") && state.capsLock === true) lights.push({icon:"caps-lock", width:16});

    const num = settings.num || "off";
    if (typeof state.numLock === "boolean" && (num === "always" || num === (state.numLock ? "on" : "off"))) {
        lights.push({label:"Num", short:"N", on:state.numLock, width:36});
    }
    if (enabled("scroll") && state.scrollLock === true) lights.push({label:"Scr", short:"S", on:true, width:29});
    return lights;
}

function drawLight(nodes, light, x, y, width, height) {
    if (light.icon) {
        const size = Math.min(width, height, 18);
        nodes.push({icon:light.icon, rect:[x + (width - size)/2, y + (height - size)/2, size, size], fill:GREEN});
        return;
    }
    const narrow = width <= 16;
    const hasDot = light.short !== undefined;
    const label = narrow && hasDot ? light.short : light.label;
    const size = height === 11 || (narrow && label.length >= 3) ? 9 : narrow ? 10 : 12;
    const centerY = y + height/2;
    const lead = hasDot ? (narrow ? 5 : 7) : 0;
    if (hasDot) {
        const circle = [x + lead/2, centerY, narrow ? 1.8 : 2.25];
        nodes.push(light.on ? {circle, fill:GREEN} : {circle, stroke:ORANGE, width:1.2});
    }
    nodes.push({text:label, at:[x + (width + lead)/2, centerY + size*0.34], align:"center",
        size, weight:600, fill:light.muted ? "$muted" : "$text", max_width:width - lead});
}

function refresh(input) {
    const lights = lightsFor(input.inputState || {}, input.settings || {});
    if (!lights.length) return {pinned:null};

    let width = 0;
    const nodes = [];
    for (const light of lights) {
        drawLight(nodes, light, width, 0, light.width, 22);
        width += light.width + 4;
    }
    const pinned = {canvas:{width:width - 4, nodes}};
    if (input.supports_pinned_side_canvas) {
        const side = [];
        const columns = Math.min(2, lights.length);
        const w = 32 / columns;
        const h = lights.length > 2 ? 11 : 22;
        lights.forEach((light, i) => drawLight(side, light, (i % columns)*w, Math.floor(i / columns)*h, w, h));
        pinned.side_canvas = {width:32, nodes:side};
    }
    return {pinned};
}
