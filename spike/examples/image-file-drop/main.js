function refresh({settings}) {
    const format = settings['output-format'].toUpperCase();
    return {status: {
        state: 'idle',
        label: `另存为 ${format}`,
        note: `最长边 ${settings['longest-edge']} px，等比缩小。`
    }};
}

function fileDrop({files, settings}) {
    const format = settings['output-format'];
    return {files: files.map((_, source) => {
        const result = {source, format, maxSide: Number(settings['longest-edge'])};
        if (format === 'jpeg') result.quality = Number(settings['jpeg-quality']);
        return result;
    })};
}
