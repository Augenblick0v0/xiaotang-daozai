const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const root = path.join(__dirname, "..");
const manifest = require("../plugin.json");
const sdk = vm.createContext({});
vm.runInContext(fs.readFileSync(path.join(root, "main.js"), "utf8"), sdk);
const sample = require("./all-on.json");
const texts = canvas => canvas.nodes.filter(node => node.text).map(node => node.text).join("|");
const render = (state, settings = {}, side = true) => sdk.refresh({inputState:state, settings, supports_pinned_side_canvas:side});
const quiet = {language:"zh-CN", method:"微软拼音", mode:"native", capsLock:false, numLock:true, scrollLock:false};

test("纯常驻插件只声明常驻、设置及读取输入状态的能力", () => {
    assert.equal(manifest.owner, "pages");
    assert.deepEqual(manifest.capabilities, ["island.pinned", "settings", "input.state"]);
    assert.equal(manifest.navigationIcon, undefined);
    assert.equal(manifest.statusLayout, undefined);
    assert.deepEqual(Object.keys(render(quiet)), ["pinned"]);
});

test("启动、焦点缺失和未知模式均淡显等宽占位，关闭全部灯后释放空间", () => {
    const normalWidth = render(quiet).pinned.canvas.width;
    for (const state of [null, {...quiet, mode:null}, {...quiet, language:null}, {...quiet, language:"und"}]) {
        const {canvas, side_canvas} = render(state).pinned;
        assert.equal(canvas.width, normalWidth);
        for (const slide of [canvas, side_canvas]) {
            assert.equal(texts(slide), "—");
            assert.equal(slide.nodes[0].fill, "$muted");
        }
    }
    const next = render({...quiet, mode:null, numLock:false}).pinned.canvas;
    assert.equal(texts(next), "—|Num");
    assert.ok(next.nodes.some(node => node.circle && node.stroke && !node.fill));
    assert.equal(render(sample.inputState, {language:"false", caps:"false", num:"never", scroll:"false"}).pinned, null);
});

test("中与英共用位置，英语布局和东亚输入法的英文模式均显示英", () => {
    const native = render(quiet).pinned.canvas;
    const english = render({...quiet, mode:"alphanumeric"}).pinned.canvas;
    assert.equal(texts(native), "中");
    assert.equal(texts(english), "英");
    assert.equal(native.width, english.width);
    assert.equal(native.nodes.length, 1);
    for (const [language, mode, label] of [["en-US", null, "英"], ["en-GB", "alphanumeric", "英"],
        ["ja-JP","alphanumeric","英"], ["ko-KR","alphanumeric","英"],
        ["ja-JP","native","日"], ["ko-KR","native","한"], ["fr-FR",null,"FR"]]) {
        const {canvas, side_canvas} = render({...quiet, language, mode}).pinned;
        assert.equal(texts(canvas), label);
        assert.equal(texts(side_canvas), label);
    }
});

test("常驻使用原生大写箭头，数字和滚动锁定有可辨认的紧凑标签", () => {
    const pinned = render(sample.inputState, sample.settings).pinned;
    assert.equal(texts(pinned.canvas), "英|Num|Scr");
    assert.equal(texts(pinned.side_canvas), "英|N|S");
    for (const canvas of [pinned.canvas, pinned.side_canvas]) {
        assert.equal(canvas.nodes.filter(node => node.icon === "caps-lock").length, 1);
        assert.equal(canvas.nodes.filter(node => node.circle && node.fill).length, 2);
    }
    const withoutCaps = render(sample.inputState, {caps:"false", num:"never", scroll:"false"}).pinned.canvas;
    assert.equal(texts(withoutCaps), "英");
    assert.equal(withoutCaps.nodes.length, 1);
    assert.ok(!Object.hasOwn(render(quiet, {}, false).pinned, "side_canvas"));
});

test("数字锁定各显示偏好和三种锁定键的全部组合适配顶部与侧边", () => {
    for (const capsLock of [false, true]) for (const scrollLock of [false, true]) {
        for (const numLock of [false, true]) for (const num of ["off", "on", "always", "never"]) {
            const {pinned} = render({...quiet, capsLock, scrollLock, numLock}, {num});
            const showNum = num === "always" || num === (numLock ? "on" : "off");
            assert.equal(texts(pinned.canvas).includes("Num"), showNum);
            assert.equal(texts(pinned.canvas).includes("Scr"), scrollLock);
            for (const canvas of [pinned.canvas, pinned.side_canvas]) {
                assert.ok(canvas.width <= (canvas === pinned.canvas ? 156 : 32));
                assert.equal(canvas.nodes.some(node => node.icon === "caps-lock"), capsLock);
                assert.equal(canvas.nodes.filter(node => node.circle && node.stroke).length, Number(showNum && !numLock));
                for (const node of canvas.nodes) {
                    if (node.rect) {
                        const [x,y,w,h] = node.rect;
                        assert.ok(x >= 0 && x + w <= canvas.width && y >= 0 && y + h <= 22);
                    } else if (node.circle) {
                        const [x,y,r] = node.circle;
                        assert.ok(x-r >= 0 && x+r <= canvas.width && y-r >= 0 && y+r <= 22);
                    } else {
                        const [x,y] = node.at;
                        assert.ok(x - node.max_width/2 >= 0 && x + node.max_width/2 <= canvas.width);
                        assert.ok(y > 0 && y < 22);
                    }
                }
            }
        }
    }
});
