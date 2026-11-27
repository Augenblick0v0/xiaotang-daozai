function refresh() {
    return {
        status: {
            state: "idle",
            label: "另存为 UTF-8 无 BOM",
            note: "保留文件内容和换行。拖入后点击保存结果，副本会存到原文件旁。"
        }
    };
}

function fileDrop({files}) {
    // 宿主读取时去掉 UTF-8 BOM。保留其余文本原样，并沿用每个源文件的扩展名。
    return {files: files.map(({text}, source) => ({source, text}))};
}
