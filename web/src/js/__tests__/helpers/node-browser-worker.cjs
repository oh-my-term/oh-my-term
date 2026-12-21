// Run actual browser worker source on a real Node worker thread in tests.
const { Worker: Thread } = require('node:worker_threads');
const { resolveObjectURL } = require('node:buffer');
class BrowserWorker {
    constructor(url) {
        this.ready = resolveObjectURL(url).text().then((source) => {
            const thread = new Thread(`
                const { parentPort } = require('node:worker_threads');
                globalThis.crypto = require('node:crypto').webcrypto;
                globalThis.self = globalThis;
                self.postMessage = (data, transfer) => parentPort.postMessage(data, transfer);
                parentPort.on('message', (data) => self.onmessage({ data }));
                ${source}
            `, { eval: true });
            thread.on('message', (data) => this.onmessage?.({ data }));
            thread.on('error', (error) => this.onerror?.(error));
            if (this.stopped) thread.terminate();
            return thread;
        });
    }
    postMessage(data) { this.ready.then((thread) => { if (!this.stopped) thread.postMessage(data); }).catch((error) => this.onerror?.(error)); }
    terminate() { this.stopped = true; this.ready.then((thread) => thread.terminate()); }
}
module.exports = { BrowserWorker };
