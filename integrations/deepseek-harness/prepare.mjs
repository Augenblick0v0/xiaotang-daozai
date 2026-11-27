import { randomBytes } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { isAbsolute, join } from 'node:path';
import { SOURCE } from './transport.mjs';

const [file, destination] = process.argv.slice(2);
if (!file || !destination || !isAbsolute(file) || !isAbsolute(destination)) {
  console.error('请提供岛仔复制的凭据绝对路径，以及一个尚不存在的适配器目录绝对路径。');
  process.exit(1);
}
const descriptor = JSON.parse(await readFile(file, 'utf8'));
if (descriptor?.source !== SOURCE || descriptor?.version !== 1 || descriptor?.host !== '127.0.0.1') {
  console.error(`请使用来源 ${SOURCE} 的岛仔通知凭据。`);
  process.exit(1);
}

// 使用系统分配的本机端口。随机路径只供当前 Harness 界面领取跳转。
const socket = createServer();
const port = await new Promise((resolve, reject) => {
  socket.once('error', reject);
  socket.listen(0, '127.0.0.1', () => resolve(socket.address().port));
});
await new Promise(resolve => socket.close(resolve));
const route = randomBytes(24).toString('hex');
await mkdir(destination);
for (const name of ['package.json', 'cordis.patch.yml', 'index.mjs', 'transport.mjs', 'navigation-client.js']) {
  let text = await readFile(new URL(`./${name}`, import.meta.url), 'utf8');
  if (name === 'navigation-client.js') {
    text = text.replace('__DAOZAI_NAVIGATION_ENDPOINT__', `http://127.0.0.1:${port}/${route}`);
  }
  await writeFile(join(destination, name), text, { flag: 'wx' });
}
await writeFile(join(destination, 'connection.json'), JSON.stringify({ file, port, route }), { flag: 'wx' });
console.log(destination);
