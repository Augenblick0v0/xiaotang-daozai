const pages = {"1":"music","2":"focus","3":"calendar","4":"weather"};

function refresh() {
    return {status:{state:"idle",label:"数字键切页",summary:"1 音乐 · 2 专注 · 3 日程 · 4 天气"}};
}

function event({event}) {
    const view = refresh();
    return event.name === "keyboard.key" && pages[event.key]
        ? {...view, goto:pages[event.key]}
        : view;
}
