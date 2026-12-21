import { once } from 'node:events';
import { createServer } from 'node:http';
import { createServer as createViteServer } from 'vite';
import { readSource } from './source.js';

const fragments = ['app', 'keyboard', 'utils', 'settings', 'terminal', 'proto', 'e2e'];
const root = new Function(readSource('js/proto_gen.js') + '\nreturn $root')();

// 每个测试使用独立窗口，关闭时同时移除键盘安装的全局事件和计时器。
export const keyboardClasses = new Function('window', '$root', `
    const { document, navigator, localStorage, getComputedStyle, setTimeout, clearTimeout, setInterval, clearInterval } = window;
    ${readSource('js/soft_keyboard.js').replace(/^export /gm, '')}
    return { SoftKeyboard, KeyboardApp: class {
        ${fragments.map(name => readSource('js/' + name + '.js')).join('\n')}
    } };
`);

// 复用 Vite 的 WebSocket 服务，只监听回环地址，逐帧核对终端实际收到的输入。
export async function keyboardTransport() {
    const server = createServer();
    const vite = await createViteServer({
        configFile: false,
        optimizeDeps: { noDiscovery: true, include: [] },
        server: { middlewareMode: true, watch: null, ws: { server } },
    });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const connected = new Promise(resolve => vite.ws.on('connection', resolve));
    const ws = new WebSocket(`ws://127.0.0.1:${server.address().port}/?token=${vite.config.webSocketToken}`, 'vite-hmr');
    await once(ws, 'open');
    const peer = await connected;
    const frames = [];
    peer.on('message', frame => frames.push(frame));
    const currentKey = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
    const session = { currentKey, currentKv: 1, senderId: 1, sendSeq: 0 };
    return {
        root, ws, session,
        async read(app, from) {
            await session._sendQueue;
            while (frames.length < session.sendSeq) await once(peer, 'message');
            return Promise.all(frames.slice(from).map(async frame => {
                const { header, body } = app._decodeFrame(frame);
                if (header.type !== app.MsgType.TYPE_INPUT) throw Error('收到非输入帧');
                const data = await app._e2eDecrypt(session, frame.subarray(2, frame.length - body.length), body);
                return new TextDecoder().decode(data);
            }));
        },
        async close() {
            ws.close();
            await vite.close();
            server.close();
        },
    };
}
