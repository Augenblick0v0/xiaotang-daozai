const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const sdk = vm.createContext({});
vm.runInContext(fs.readFileSync(path.join(__dirname, "..", "main.js"), "utf8"), sdk);
const sample = require("./all-on.json");
const texts = canvas => canvas.nodes.filter(node => node.text).map(node => node.text).join("|");
const render = (state, settings = {}, side = true) => sdk.refresh({inputState:state, settings, supports_pinned_side_canvas:side});
const quiet = {language:"zh-CN", method:"微软拼音", mode:"native", capsLock:false, numLock:true, scrollLock:false};

test("启动未观测、切窗模式未知均撤下旧灯，并保留独立的锁定状态", () => {
    assert.equal(render(null).pinned, null);
    assert.match(texts(render(null).canvas), /模式未知/);
    assert.equal(render(quiet).pinned.canvas.nodes[1].text, "中");
    const next = render({...quiet, method:"其他输入法", mode:null, numLock:false});
    assert.equal(texts(next.pinned.canvas), "Num 关");
    assert.match(texts(next.canvas), /模式未知\|其他输入法/);
    assert.equal(render({...quiet, mode:null}).pinned, null);
});

test("输入法内切换中和 EN，识别其他语言布局", () => {
    assert.equal(texts(render(quiet).pinned.canvas), "中");
    assert.equal(texts(render({...quiet, mode:"alphanumeric"}).pinned.canvas), "EN");
    assert.equal(texts(render({...quiet, language:"en-US", mode:null}).pinned.canvas), "EN");
    assert.equal(texts(render({...quiet, language:"ja-JP"}).pinned.canvas), "日");
    assert.equal(texts(render({...quiet, language:"ko-KR"}).pinned.canvas), "한");
    assert.equal(texts(render({...quiet, language:"fr-FR", mode:null}).pinned.canvas), "FR");
    assert.equal(render({...quiet, language:null}).pinned, null);
});

test("设置只调整常驻灯，不改变详情；侧边使用专属紧凑排布", () => {
    const full = render(sample.inputState, sample.settings);
    assert.match(texts(full.pinned.canvas), /^EN\|Num 开\|Scr$/);
    assert.match(texts(full.pinned.side_canvas), /^EN\|N\+\|S$/);
    for (const canvas of [full.canvas, full.pinned.canvas, full.pinned.side_canvas]) {
        assert.equal(canvas.nodes.filter(node => node.icon === "caps-lock").length, 1);
    }
    const hidden = render(sample.inputState, {language:"false", caps:"false", num:"never", scroll:"false"});
    assert.equal(hidden.pinned, null);
    assert.equal(texts(hidden.canvas), texts(full.canvas));
    assert.ok(!Object.hasOwn(render(quiet, {}, false).pinned, "side_canvas"));
});

test("三只锁定灯全部组合和数字锁定的四种偏好均适配两个方向", () => {
    for (const capsLock of [false, true]) {
        for (const scrollLock of [false, true]) {
            for (const numLock of [false, true]) {
                for (const num of ["off", "on", "always", "never"]) {
                    const {pinned} = render({...quiet, capsLock, scrollLock, numLock}, {num});
                    const showNum = num === "always" || num === (numLock ? "on" : "off");
                    assert.equal(texts(pinned.canvas).includes("Num"), showNum);
                    assert.equal(texts(pinned.canvas).includes("Scr"), scrollLock);
                    for (const canvas of [pinned.canvas, pinned.side_canvas]) {
                        assert.ok(canvas.width <= (canvas === pinned.canvas ? 156 : 32));
                        assert.equal(canvas.nodes.some(node => node.icon === "caps-lock"), capsLock);
                        for (const node of canvas.nodes) {
                            if (node.rect) {
                                const [x,y,w,h] = node.rect;
                                assert.ok(x >= 0 && x + w <= canvas.width && y >= 0 && y + h <= 22);
                            } else {
                                const [x,y] = node.at;
                                assert.ok(x - node.max_width/2 >= 0 && x + node.max_width/2 <= canvas.width);
                                assert.ok(y > 0 && y < 22);
                            }
                        }
                    }
                }
            }
        }
    }
});
