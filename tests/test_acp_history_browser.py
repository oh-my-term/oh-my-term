#!/usr/bin/env python3
"""用真实 Chromium 和 IndexedDB 检查 Agent 会话分页与旧库迁移。"""

import json
import os
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread

from playwright.sync_api import sync_playwright


class HistoryHandler(SimpleHTTPRequestHandler):
    def do_POST(self):
        query = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        history = self.server.history.get(query['sessionId']) if self.path == '/history-page' else None
        if not history or query['op'] != 'history_page' or query['history_epoch'] != history['epoch']:
            self.send_error(404)
            return
        if 'started' in history:
            history['started'].set()
            if not history['release'].wait(8):
                self.send_error(504)
                return
        before = query['before_seq']
        floor = history['floor']
        events = [{"v": 1, "seq": seq, "ts": seq, "event": {"type": "queue_update", "items": []}}
                  for seq in range(max(floor, before - query['limit']), min(before, history['end'] + 1))]
        payload = json.dumps({"v": 1, "seq": 0, "ts": 0, "event": {
            "type": query['op'], "request_id": query['request_id'], "history_epoch": history['epoch'],
            "before_seq": before, "history_floor": floor, "events": events,
        }}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def setup_history_view(page):
    page.add_style_tag(url="/styles.css")
    page.evaluate("""async () => {
        const { AcpSessionView, acpHistorySummary } = await import('./js/acp_view.js');
        window.mountHistoryView = (sessionId, sendCommand) => {
            document.body.replaceChildren();
            const host = document.createElement('div');
            host.style.height = '440px';
            document.body.append(host);
            const view = new AcpSessionView(host, { sessionId, historyCache: cache, session: { agent_state: 'idle' },
                sendCommand: sendCommand || (command => sendHistory(view, command)),
                saveHistoryArchive: (text, name) => {
                    const url = URL.createObjectURL(new Blob([text], { type: 'application/json' }));
                    const link = document.createElement('a');
                    link.href = url;
                    link.download = name;
                    document.body.append(link);
                    link.click();
                    link.remove();
                    setTimeout(() => URL.revokeObjectURL(url), 1000);
                },
            });
            return view;
        };
        window.feed = (view, rows) => view.handleRawOutput(rows.map(row => JSON.stringify(row)).join('\\n'));
        window.sendHistory = async (view, command) => {
            if (command.op !== 'history_page') return true;
            const response = await fetch('/history-page', { method: 'POST',
                body: JSON.stringify({ sessionId: view.sessionId, ...command }) });
            if (!response.ok) return false;
            feed(view, [await response.json()]);
            return true;
        };
        window.begin = (after, latest, epoch, first = after + 1, floor = 1, restored_history) => env(0, {
            type: 'snapshot_begin', after_seq: after, first_seq: first, latest_seq: latest,
            history_epoch: epoch, history_floor: floor, history_paged: true, state: 'idle', restored_history,
        });
        window.end = (latest, epoch, pending = []) => env(0, {
            type: 'snapshot_end', latest_seq: latest, history_epoch: epoch, pending_permission_ids: pending, state: 'idle',
        });
        window.rows = (first, last) => Array.from({ length: last - first + 1 }, (_, i) => {
            const seq = first + i;
            return env(seq, { type: 'user_message', turn_id: 't-' + seq, text: '记录 ' + seq });
        });
        window.nextFrame = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        window.summary = acpHistorySummary;
        window.approval = (seq, requestId) => env(seq, {
            type: 'permission_request', request_id: requestId, title: requestId,
            options: [{ option_id: 'once', name: '允许一次', kind: 'allow_once' }],
        });
    }""")


def check_history_view(page):
    setup_history_view(page)
    page.evaluate("""async () => {
        const id = '跨页工具';
        const epoch = '工具历史代次';
        const original = rows(1, 320);
        original[222] = env(223, { type: 'tool_call', turn_id: '跨页', tool_call_id: '跨页工具',
            title: '跨页原始标题', kind: 'read', raw_input: { path: '文件正文路径' } });
        original[224] = env(225, { type: 'tool_call_update', turn_id: '跨页', tool_call_id: '跨页工具',
            status: 'completed', raw_output: '跨页工具完整输出' });
        await save(id, original, 1, epoch);
        await cache.saveDetails(id, epoch, original.slice(222, 225));
        const view = mountHistoryView(id);
        check(await view.ensureCacheHydrated(), '从真实 IndexedDB 打开会话');
        check(view._history.first === 225 && view.lastSeq === 320, '首次打开只装入最后 96 条');
        check(!view.getHistorySyncCommand().resume_history, '缓存水位不会把首次打开变成订阅续传');
        feed(view, [begin(320, 320, epoch, 0), end(320, epoch)]);
        feed(view, [approval(321, '已经处理的审批')]);
        const command = view.getHistorySyncCommand();
        check(command.resume_history && command.after_seq === 321, '首个快照完成后才能从游标续传');
        await nextFrame();
        check(view.stream.querySelector('.acp-perm-card.pending button:not([disabled])'), '实时审批可操作');

        view.autoFollow = false;
        view.streamWrap.scrollTop = 850;
        view._previousScrollTop = view.streamWrap.scrollTop;
        await nextFrame();
        const edge = view.streamWrap.getBoundingClientRect().top;
        const anchor = [...view.stream.querySelectorAll('.acp-msg-row')].find(row => row.getBoundingClientRect().top >= edge);
        const top = anchor.getBoundingClientRect().top;
        const obsolete = view._loadOlder(true);
        view.setReconnectState({ status: 'reconnecting' });
        const missed = rows(322, 555);
        missed[1] = approval(323, '已经过期的审批');
        missed[83] = env(405, { type: 'permission_resolved', request_id: '已经处理的审批', outcome: 'cancelled' });
        missed[232] = approval(554, '当前审批');
        view.setReconnectState(null);
        feed(view, [begin(320, 555, epoch)]);
        view.render();
        check(view.stream.querySelector('.acp-perm-card.pending button').disabled, '恢复期间旧审批暂停');
        feed(view, [approval(321, '已经处理的审批'), ...missed, end(555, epoch, ['当前审批'])]);
        await obsolete;
        await nextFrame();
        check(view._history.first === 225 && view.lastSeq === 555, '过期前页读取不应用，重叠快照补齐 234 条');
        check(anchor.isConnected && Math.abs(anchor.getBoundingClientRect().top - top) < 2, '续传保留屏幕上的阅读位置');
        check(view.stream.querySelectorAll('.acp-perm-card.pending button:not([disabled])').length === 1
            && view.stream.querySelector('[data-request-id="当前审批"] button:not([disabled])'), '只有当前待审批项可操作');
        check(view.stream.querySelector('[data-request-id="已经处理的审批"].resolved'), '续传更新已处理审批');

        check(!view.stream.textContent.includes('跨页工具完整输出'), '折叠工具时正文未渲染');
        const toolToggle = view.stream.querySelector('.acp-tool-header');
        toolToggle.focus({ preventScroll: true });
        toolToggle.click();
        await view._pageJob?.promise;
        await nextFrame();
        window.historyView = view;
    }""")
    page.wait_for_function("document.querySelector('.acp-tool-output')?.textContent === '跨页工具完整输出'")
    page.evaluate("""async () => {
        const view = historyView;
        const body = view.stream.querySelector('.acp-tool-body');
        check(body.textContent.includes('文件正文路径'), '跨两页找到工具输入与输出');
        check(view.stream.querySelector('.acp-tool-title').textContent === '跨页原始标题', '跨页保留工具标题');
        check(view._history.first === 129, '工具自动补齐一页');

        view.streamWrap.scrollTop = 560;
        view._previousScrollTop = view.streamWrap.scrollTop;
        await nextFrame();
        view.streamWrap.scrollTop = 400;
        const edge = view.streamWrap.getBoundingClientRect().top;
        const anchor = [...view.stream.querySelectorAll('.acp-msg-row')].find(row => row.getBoundingClientRect().top >= edge);
        const top = anchor.getBoundingClientRect().top;
        await nextFrame();
        await view._pageJob?.promise;
        check(view._history.first === 33 && view.lastSeq === 555, '向上滚动加载连续页并保留实时游标');
        check(anchor.isConnected && Math.abs(anchor.getBoundingClientRect().top - top) < 2, '向上翻页保留阅读锚点');
        check(view.stream.querySelector('.acp-tool-output')?.textContent === '跨页工具完整输出', '继续翻页保留已展开的完整正文');
        await Promise.allSettled(view._cacheWrites);
        const tail = await cache.load(view.sessionId);
        check(tail.lastSeq === 555 && tail.events[0].seq === 460 && tail.localFloor === 1, '续传合并到最近一页且保留本地更早历史');
        for (const before of [460, 364, 268, 172]) {
            const cached = await cache.loadBefore(view.sessionId, '工具历史代次', before, 96);
            check(cached.length === 96 && cached[0].seq === before - 96 && cached.at(-1).seq === before - 1,
                '已提交历史连续，没有遗漏恢复缺口 ' + before);
        }
        view.destroy();
    }""")

    page.evaluate("""async () => {
        const id = '跨页思考';
        const epoch = '思考历史代次';
        const thought = (seq, text) => env(seq, { type: 'agent_thought_chunk', turn_id: '跨页思考', text });
        const history = rows(1, 200);
        history[103] = thought(104, '上一页·');
        history[104] = thought(105, '这一页·');
        await save(id, history, 1, epoch);
        await cache.saveDetails(id, epoch, history.slice(103, 105));
        const view = mountHistoryView(id);
        await view.ensureCacheHydrated();
        feed(view, [begin(200, 200, epoch, 0), end(200, epoch)]);
        await nextFrame();
        check(view._history.first === 105 && !view.stream.querySelector('.acp-thought-body'), '跨页思考初始只显示摘要');
        view.stream.querySelector('.acp-thought-toggle').click();
        // 详情页查询已经发起，但 IndexedDB 事务完成前换到下一次订阅。
        view.setReconnectState({ status: 'reconnecting' });
        view.setReconnectState(null);
        feed(view, [begin(200, 200, epoch, 0), end(200, epoch)]);
        window.historyView = view;
    }""")
    page.wait_for_function("document.querySelector('.acp-thought-body')?.textContent === '上一页·这一页·'")
    page.evaluate("""async () => {
        const view = historyView;
        const thought = (seq, text) => env(seq, { type: 'agent_thought_chunk', turn_id: '实时思考', text });
        const tail = thought(202, '重连续上');
        await save('跨页思考', [tail], 1, '思考历史代次');
        await cache.saveDetails('跨页思考', '思考历史代次', [tail]);
        feed(view, [thought(201, '实时开头·'), begin(201, 202, '思考历史代次'), summary(tail), end(202, '思考历史代次')]);
        await nextFrame();
        view.stream.querySelector('.acp-thought-block:last-child .acp-thought-toggle').click();
    }""")
    page.wait_for_function("document.querySelector('.acp-thought-block:last-child .acp-thought-body')?.textContent === '实时开头·重连续上'")
    page.evaluate("historyView.destroy()")


def check_history_gaps(page):
    page.evaluate("""async () => {
        const epoch = '同一代次';
        const id = '有两处缺口';
        const thought = (seq, text) => env(seq, { type: 'agent_thought_chunk', turn_id: '同一轮', text });
        const assistant = (seq, text) => env(seq, { type: 'agent_message_chunk', turn_id: '同一轮', text });
        const tool = (seq, event) => env(seq, { turn_id: '同一轮', tool_call_id: '同一个工具', ...event });
        const cacheRows = [
            ...rows(1, 5), thought(6, '旧段思考'),
            thought(95, '中段思考'), tool(96, { type: 'tool_call', title: '中段工具', raw_input: '中段输入' }),
            ...rows(97, 97), approval(98, '同一个审批'), ...rows(99, 99), assistant(100, '中段回复'),
            assistant(1001, '新段回复'), thought(1002, '新段思考'),
            tool(1003, { type: 'tool_call_update', title: '新段工具', raw_output: '新段输出' }),
            ...rows(1004, 1005), approval(1006, '同一个审批'),
        ];
        await save(id, cacheRows, 999, epoch);
        await cache.saveDetails(id, epoch, cacheRows);
        window.historyCommands = [];
        const view = mountHistoryView(id, cmd => { historyCommands.push(cmd); return sendHistory(view, cmd); });
        window.historyView = view;
        view.autoFollow = false;
        check(await view.ensureCacheHydrated() && view._history.first === 1001, '从本地装入最近一段');
        await view._loadOlder(true);
        check(view._pageError === 'history_connecting' && view._history.first === 1001,
            '未收到设备水位时不跨越缺口');
        check(!view.stream.querySelector('.acp-history-gap'), '离线时没有缺失提示');
        feed(view, [begin(1006, 1006, epoch, 0, 999), approval(0, '同一个审批'),
            end(1006, epoch, ['同一个审批'])]);
        window.historyRead = view._loadOlder(true);
    }""")
    page.wait_for_function("historyCommands.some(cmd => cmd.op === 'history_page')")
    page.evaluate("""async () => {
        const view = historyView;
        const request = historyCommands[0];
        check(request.before_seq === 1001, '先请求设备历史补齐局部缺口');
        await historyRead;
        check(view._history.first === 999 && !view.stream.querySelector('.acp-history-gap'), '设备仍有记录，连续翻页');
        window.newestTool = view.items.find(item => item.kind === 'tool');
        view.stream.querySelector('.acp-tool-header').click();
    }""")
    page.wait_for_function("document.querySelector('.acp-tool-output')?.textContent === '新段输出'")
    page.evaluate("""async () => {
        const view = historyView;
        const gaps = () => [...view.stream.querySelectorAll('.acp-history-gap')].map(node => node.textContent);
        check(view._history.first === 999 && !gaps().length, '展开详情不会自动跨过历史缺口');
        view.stream.querySelector('.acp-tool-header').click();
        view.setReconnectState({ status: 'reconnecting' });
        view.setReconnectState(null);
        feed(view, [begin(1006, 1006, '同一代次', 0, 999), end(1006, '同一代次', ['同一个审批'])]);
        await nextFrame();
        const toggle = view.stream.querySelector('.acp-tool-header');
        const edge = view.streamWrap.getBoundingClientRect().top;
        const anchor = [...view.stream.querySelectorAll('.acp-msg-row')].find(row => row.getBoundingClientRect().top >= edge);
        const top = anchor.getBoundingClientRect().top;
        toggle.click();
        const reading = view._pageJob;
        check(reading && !reading.manual, '工具先发起本地分页查询');
        view.historyMore.click();
        view.historyMore.click();
        check(view._pageJob === reading, '两次点击复用正在进行的查询');
        await reading.promise;
        await nextFrame();
        check(view._history.first === 95 && gaps().length === 1 && gaps()[0].includes('101–998'),
            '首个点击翻到最近缓存段，重复点击只跨过一个缺口');
        check(anchor.isConnected && Math.abs(anchor.getBoundingClientRect().top - top) < 2, '跨缺口保留阅读锚点');
        check(view.items.filter(item => item.kind === 'assistant').map(item => item.text).join('|') === '中段回复|新段回复',
            '同一轮回复不跨缺口拼接');
        const tools = view.items.filter(item => item.kind === 'tool');
        check(tools.length === 2 && tools[1] === newestTool && tools[1].expanded
            && view.stream.querySelector('.acp-tool-output')?.textContent === '新段输出', '跨缺口保留独立工具和展开状态');
        check(view.stream.querySelectorAll('.acp-perm-card.pending').length === 1, '旧段的同名审批不进入待处理');
        view.stream.querySelector('.acp-tool-header').click();
    }""")
    page.wait_for_function("document.querySelector('.acp-tool-body')?.textContent.includes('中段输入')")
    page.evaluate("""async () => {
        const view = historyView;
        const gaps = [...view.stream.querySelectorAll('.acp-history-gap')];
        await view._loadOlder();
        check(view._history.first === 95 && view.stream.querySelectorAll('.acp-history-gap').length === 1,
            '自动读取在第二个缺口前停下');
        view.historyMore.click();
        await view._pageJob?.promise;
        const updatedGaps = view.stream.querySelectorAll('.acp-history-gap');
        check(view._history.first === 1 && updatedGaps.length === 2 && updatedGaps[0].textContent.includes('7–94')
            && updatedGaps[1].textContent === gaps[0].textContent,
            '重复翻页可到达更旧的缓存段');
        const thoughts = view.items.filter(item => item.kind === 'thought');
        check(thoughts.length === 3, '跨缺口的同一轮思考保持独立');
        view.stream.querySelector('.acp-thought-toggle').click();
        check(view.historyMore.hidden && view.lastSeq === 1006 && historyCommands.length === 1,
            '缓存已读完，实时游标和设备请求数保持独立');
        check(view.stream.querySelector('.acp-tool-body')?.textContent.includes('中段输入'),
            '向更前翻页后缓存工具仍展开并显示原有详情');
    }""")
    page.wait_for_function("document.querySelector('.acp-thought-body')?.textContent === '旧段思考'")
    page.locator(".acp-composer-input").fill("跨过缺口后发送提示")
    page.locator(".acp-send-btn").click()
    page.evaluate("""async () => {
        const view = historyView;
        const prompt = historyCommands.at(-1);
        check(prompt.op === 'prompt' && prompt.text === '跨过缺口后发送提示', '历史分页不影响真实发送入口');
        view.setReconnectState({ status: 'reconnecting' });
        view.setReconnectState(null);
        const resume = view.getHistorySyncCommand();
        check(resume.after_seq === 1006 && resume.resume_history, '断线续传仍从实时尾部开始');
        feed(view, [begin(1006, 1008, resume.history_epoch, 1007, 999),
            env(1007, { type: 'user_message', text: prompt.text, client_req_id: prompt.client_req_id }),
            env(1008, { type: 'agent_message_chunk', text: '恢复后回复' }), end(1008, resume.history_epoch)]);
        await nextFrame();
        check(view.lastSeq === 1008 && view.stream.textContent.includes('恢复后回复')
            && view.stream.querySelectorAll('.acp-history-gap').length === 2, '实时恢复与已有历史段分别保留');
        view.destroy();

        const id = '另一处清掉缓存';
        const epoch = '缓存淘汰代次';
        await save(id, [...rows(4, 6), ...rows(50, 55)], 50, epoch);
        historyCommands.length = 0;
        const next = mountHistoryView(id, cmd => { historyCommands.push(cmd); return sendHistory(next, cmd); });
        window.historyView = next;
        next.autoFollow = false;
        await next.ensureCacheHydrated();
        await cache.remove(id);
        feed(next, [begin(55, 55, epoch, 0, 50), end(55, epoch)]);
        window.historyRead = next._loadOlder(true);
    }""")
    page.wait_for_function("historyCommands.some(cmd => cmd.op === 'history_page')")
    page.evaluate("""async () => {
        const view = historyView;
        await historyRead;
        check(!view._pageError && view.historyMore.hidden && view._history.localFloor === 0,
            '缓存已被清理时终止翻页，不重复报错');
        await view._loadOlder(true);
        check(historyCommands.length === 1 && view.lastSeq === 55, '过时缓存水位不引起重复设备请求');
        view.destroy();
    }""")


def check_history_capacity(page):
    page.evaluate("""async () => {
        const id = '本机独有的历史';
        const epoch = '容量历史代次';
        const bytes = new Uint8Array(256);
        crypto.getRandomValues(bytes);
        const text = btoa(String.fromCharCode(...bytes));
        const writePage = first => save(id, batch(first, first + 95).map(row => {
            row.event = { type: 'user_message', text: '记录 ' + row.seq,
                attachments: [{ name: '附件', data_b64: text + row.seq }] };
            return row;
        }), first, epoch);
        for (const first of [1, 97, 193]) {
            const saved = await writePage(first);
            check(!saved.error && !saved.unsaved.length, '压缩缓存按需淘汰早期摘要');
        }
        const head = await request(cache._db.transaction('heads').objectStore('heads').get(id));
        check(head.bytes <= cache._maxBytes && head.historyFloor === 193
            && head.localFloor > 1 && head.lastSeq === 288, '容量不足时优先保留最新页');
        const noise = new Uint8Array(65536);
        crypto.getRandomValues(noise);
        const extreme = env(289, { type: 'user_message', text: btoa(String.fromCharCode(...noise)) });
        check((await save(id, [extreme], 193, epoch)).cacheIssue === 'capacity', '单条不可压缩大消息也受会话上限约束');
        check((await cache.load(id)).lastSeq === head.lastSeq, '拒绝大记录不推进缓存游标');

        const view = mountHistoryView(id);
        view.autoFollow = false;
        check(await view.ensureCacheHydrated() && view.lastSeq === head.lastSeq && !view.cacheNotice.hidden,
            '重新打开会显示本机保存的内容和容量提示');
        check(view.getHistorySyncCommand().after_seq === 0, '缓存尾页滞后时重新请求设备最新页');
        feed(view, [begin(0, 480, epoch, 385, 385), ...rows(385, 480), end(480, epoch)]);
        await Promise.allSettled(view._cacheWrites);
        check(view.lastSeq === 480 && (await cache.load(id)).lastSeq === 480
            && view.cacheNotice.textContent.includes('289'), '后续小记录可保存，先前缺失仍可见');
        view.historyMore.click();
        await view._pageJob?.promise;
        check(view._history.first === Math.max((await cache.load(id)).localFloor, head.lastSeq - 95)
            && view.stream.querySelector('.acp-history-gap')?.textContent.includes(`${head.lastSeq + 1}–384`),
            '已保存的早期记录仍可以跨缺口查看');
        view.destroy();
    }""")


def check_history_read_after_device_reply(page, other, history):
    page.evaluate("""async () => {
        const id = '并发写入的旧段';
        const epoch = '并发旧段';
        check(await save(id, [...rows(1, 5), ...rows(100, 110)], 100, epoch), '准备最近页与第一本地段');
        const view = mountHistoryView(id);
        window.historyView = view;
        view.autoFollow = false;
        await view.ensureCacheHydrated();
        feed(view, [begin(110, 110, epoch, 0, 100), end(110, epoch)]);
        view.historyMore.click();
    }""")
    try:
        assert history['started'].wait(5), "未发送设备历史请求"
        assert other.evaluate("save('并发写入的旧段', batch(50, 55), 100, '并发旧段')")
    finally:
        history['release'].set()
    page.evaluate("""async () => {
        const view = historyView;
        await view._pageJob?.promise;
        check(view._history.first === 50 && view.stream.querySelector('.acp-history-gap')?.textContent.includes('56–99'),
            '设备空页返回后读取另一标签页写入的最近一段');
        view.destroy();
    }""")


def check_live_history_floor(page):
    page.evaluate("""async () => {
        const id = '实时推进历史下界';
        const epoch = '实时历史';
        const initial = rows(1, 2000);
        initial[0] = env(1, { type: 'tool_call', tool_call_id: '早期正文', raw_output: 'x'.repeat(300000) });
        await save(id, initial, 1, epoch);
        await cache.saveDetails(id, epoch, [initial[0]]);
        const view = mountHistoryView(id);
        await view.ensureCacheHydrated();
        feed(view, [begin(2000, 2000, epoch, 0, 1), end(2000, epoch)]);
        const live = rows(2001, 2096).map(row => ({ ...row, history_epoch: epoch, history_floor: row.seq - 1999 }));
        for (const row of live) row.event.attachments = [{ name: '附件', data_b64: 'x'.repeat(42000) }];
        feed(view, [live[0], { ...live[0], history_floor: 1000 },
            { ...live[1], history_epoch: '过期代次', history_floor: 1000 }]);
        check(view._history.remoteFloor === 2, '旧代和重复事件不会推进实时下界');
        feed(view, live.slice(2));
        await Promise.allSettled(view._cacheWrites);
        const tail = await cache.load(id);
        const [first] = await cache.loadDetails(id, epoch, [1]);
        check(tail.historyFloor === 97 && tail.localFloor === 1 && first.event.raw_output.length === 300000,
            '同代顺序事件推进下界，容量裁剪保留本机唯一的正文');
        view.destroy();
    }""")


def check_history_archives(page):
    page.evaluate("""async () => {
        const id = '多次重启历史';
        const old = rows(1, 8);
        old[0] = env(1, { type: 'tool_call', tool_call_id: '旧代工具', raw_output: '只在本机的工具正文' });
        old[1] = approval(2, '旧代审批编号');
        old[2] = approval(3, '共用审批编号');
        old[7].event.text = '未持久化旧代尾部';
        await save(id, old, 1, '旧代');
        await cache.saveDetails(id, '旧代', [old[0]]);
        const view = mountHistoryView(id);
        window.historyView = view;
        check(await view.ensureCacheHydrated() && !view.pendingPerms.size, '离线旧审批不可操作');

        let previous = '旧代';
        for (let i = 0; i < 6; i++) {
            const epoch = '重启' + i;
            const events = rows(3, 7);
            events[0] = approval(3, '共用审批编号');
            let command;
            await view.sendHistorySync(input => { command = input; return true; });
            const start = begin(0, 7, epoch, 3, 3, { epoch: previous, first: 3, through: i ? 7 : 6 });
            const finish = end(7, epoch, ['共用审批编号']);
            start.event.sync_request_id = finish.event.sync_request_id = command.sync_request_id;
            feed(view, [start, ...events, finish]);
            await Promise.allSettled(view._cacheWrites);
            previous = epoch;
        }
        const head = await request(cache._db.transaction('heads').objectStore('heads').get(id));
        check(head.archives.length === 1 && head.archiveBytes < 2000, '重复重启不会累积设备可以重取的重叠记录');
        check(view.getHistorySyncCommand().history_epoch === '重启5' && view.lastSeq === 7
            && [...view.pendingPerms.values()].map(item => item.endSeq).join() === '3', '只使用当前代游标与审批');
    }""")
    # Both generations contain record 7. Wait for the new transcript to replace the cached preview.
    page.wait_for_function("""() => historyView.canExportHistoryArchive()
        && historyView.stream.textContent.includes('记录 7')
        && historyView.stream.querySelector('.acp-perm-btn.allow:enabled')""")
    assert "未持久化旧代尾部" not in page.locator('.acp-stream').inner_text()
    with page.expect_download() as download_info:
        assert page.evaluate("historyView.exportHistoryArchive()")
    data = json.loads(download_info.value.path().read_text())
    archived, = [row for row in data['archives'] if row['source'] == 'previous_epoch']
    assert any(row['source'] == 'current_epoch' for row in data['archives'])
    assert archived['historyEpoch'] == '旧代' and archived['source'] == 'previous_epoch'
    assert [row['seq'] for row in archived['events']] == [1, 2, 7, 8]
    assert archived['events'][0]['event']['raw_output'] == '只在本机的工具正文'
    assert archived['events'][-1]['event']['text'] == '未持久化旧代尾部'
    page.evaluate("""async () => {
        const view = historyView;
        view.destroy();
        await save('待删除归档', rows(1, 4), 2, '旧');
        await switchHistory('待删除归档', rows(1, 4), 2, '新');
        check((await cache.exportArchives('待删除归档')).archives.length === 1, '无持久化证明时保留独立的旧代');
        await cache.remove('待删除归档');
        check(!await cache.load('待删除归档') && !await cache.exportArchives('待删除归档'), '会话清理移除活跃与归档');
        const keys = await request(cache._db.transaction('summaries').objectStore('summaries').getAllKeys());
        check(keys.every(key => key[0] !== '待删除归档'), '归档键一并清理');

        const id = '跳过一次换代';
        await save(id, rows(1, 4), 1, '最早');
        const before = await cache.subscriptionCheckpoint(id);
        await switchHistory(id, rows(1, 4), 1, '最新', { epoch: '途中', first: 1, through: 4 });
        check(!await cache.confirmSubscription(id, before, {
            historyEpoch: '途中', historyFloor: 1, lastSeq: 4, events: rows(1, 4),
        }), '较早确认的订阅不能覆盖当前代次');
        check(!await save(id, rows(5, 5), 1, '途中') && (await cache.load(id)).historyEpoch === '最新',
            '恢复证明指向未缓存的旧代时，其他标签页的迟到写入也无法覆盖当前代');
    }""")


def check_history_interrupted(page, other):
    page.evaluate("""async () => {
        const id = '完整快照确认';
        await save(id, rows(1, 4), 1, '已保存');
        const view = mountHistoryView(id);
        window.historyView = view;
        check(await view.ensureCacheHydrated(), '显示已保存的原代');
        await view.sendHistorySync(input => { window.abortedSync = input.sync_request_id; return true; });
        const start = begin(0, 4, '新的代次', 1, 1, { epoch: '已保存', first: 1, through: 4 });
        start.event.sync_request_id = abortedSync;
        feed(view, [start, ...rows(1, 3)]);
        await Promise.allSettled(view._cacheWrites);
    }""")
    assert other.evaluate("(async () => (await cache.load('完整快照确认')).events.map(row => row.seq))()") == [1, 2, 3, 4]
    page.evaluate("""async () => {
        const view = historyView;
        view.setReconnectState({ status: 'reconnecting' });
        await nextFrame();
        check(view.historyEpoch === '已保存' && view.lastSeq === 4 && view.stream.textContent.includes('记录 4'),
            '断线后原代继续在当前页面阅读');
        const commandId = await view.sendHistorySync(input => input.sync_request_id);
        const lateStart = begin(0, 4, '迟到的代次');
        const lateEnd = end(4, '迟到的代次');
        lateStart.event.sync_request_id = lateEnd.event.sync_request_id = abortedSync;
        feed(view, [lateStart, ...rows(1, 4), lateEnd]);
        check(view.historyEpoch === '已保存' && view.lastSeq === 4, '迟到的重放包不会切换到已经替换的订阅');
        const start = begin(0, 5, '当前代次', 5, 1, { epoch: '已保存', first: 1, through: 4 });
        const finish = end(5, '当前代次');
        start.event.sync_request_id = finish.event.sync_request_id = commandId;
        feed(view, [start, ...rows(5, 5), finish]);
        await Promise.allSettled(view._cacheWrites);
        const current = await cache.load(view.sessionId);
        check(current.historyEpoch === '当前代次' && current.events.map(row => row.seq).join() === '1,2,3,4,5'
            && !current.archiveAvailable, '完整快照后一次提交复用原代正文');
        view.destroy();
    }""")


def check_late_missing_range(page, other):
    assert page.evaluate("save('并发补齐', batch(1, 1), 1, '相同代次')")
    assert other.evaluate("""() => save('并发补齐', [
        env(2, { type: 'agent_thought_chunk', text: '真实正文' }),
        env(3, { type: 'agent_thought_chunk', detail_deferred: true }),
    ], 1, '相同代次')""")
    page.evaluate("""async () => {
        const saved = await cache.save('并发补齐', { historyEpoch: '相同代次', lastSeq: 5, events: batch(5, 5),
            missingRanges: [{ from: 2, to: 4 }], missingDetails: [{ from: 2, to: 3 }] });
        check(JSON.stringify(saved.missingRanges) === '[{"from":4,"to":4}]'
            && !saved.missingDetails.length, '已补齐的摘要与按需加载的详情都不计入缺口');
        const current = await cache.load('并发补齐');
        check(current.missingRanges[0].from === 4 && !current.missingDetails.length, '重开只提示实际存在的缺口');
    }""")


def check_history_upgrade(old, new):
    old.evaluate("""async () => {
        const open = indexedDB.open(dbName, 2);
        open.onupgradeneeded = () => {
            const db = open.result;
            db.createObjectStore('heads', { keyPath: 'sessionId' }).createIndex('updatedAt', 'updatedAt');
            for (const name of ['summaries', 'details', 'sizes']) db.createObjectStore(name);
        };
        const db = await request(open);
        window.oldVersionClosed = false;
        db.onversionchange = () => {
            db.close();
            window.oldVersionClosed = true;
        };
        const sessionId = '双标签升级';
        const event = env(1, { type: 'agent_thought_chunk', text: '旧键中独有的正文' });
        const summary = env(1, { type: 'agent_thought_chunk', detail_deferred: true });
        const size = { seq: 1, summary: JSON.stringify(summary).length, detail: JSON.stringify(event).length };
        const tx = db.transaction(['heads', 'summaries', 'details', 'sizes'], 'readwrite');
        tx.objectStore('heads').put({ sessionId, historyEpoch: '旧键代次', localFloor: 1, historyFloor: 1,
            updatedAt: 1, lastSeq: 1, count: 1, bytes: size.summary + size.detail });
        tx.objectStore('summaries').put(summary, [sessionId, 1]);
        tx.objectStore('details').put(event, [sessionId, 1]);
        await request(tx.objectStore('sizes').put(size, [sessionId, 1]));
    }""")
    new.evaluate("""async () => {
        const id = '双标签升级';
        check(await cache.load(id) === null, '不兼容的 v2 双段键不会混入新历史');
        const event = env(1, { type: 'agent_thought_chunk', text: '重新获取的正文' });
        check(await save(id, [event, ...batch(2, 2)], 1, '旧键代次'), '升级后可重新同步旧代次');
        await cache.saveDetails(id, '旧键代次', [event]);
        await switchHistory(id, batch(3, 3), 1, '新键代次', { epoch: '旧键代次', first: 1, through: 2 });
        check((await cache.load(id)).events.map(row => row.seq).join() === '1,2,3', '换代原子移动交集并保留尾页');
        check((await cache.loadDetails(id, '新键代次', [1]))[0].event.text === '重新获取的正文', '正文随摘要一起移动');
    }""")
    assert old.evaluate("""async () => {
        if (!oldVersionClosed) return false;
        try { (await request(indexedDB.open(dbName, 2))).close(); }
        catch (error) { return error.name === 'VersionError'; }
        return false;
    }"""), "旧标签收到版本变更后不能重开旧数据库写入"
    new.evaluate("""async () => {
        const id = '双标签升级';
        await cache.remove(id);
        for (const store of ['summaries', 'details', 'sizes']) {
            const keys = await request(cache._db.transaction(store).objectStore(store).getAllKeys());
            check(keys.every(key => key[0] !== id), '删除移除所有代次的记录键');
        }
    }""")


def check_archive_state_changes(page, other):
    page.evaluate("""async () => {
        const id = '导出前被另一标签删除';
        await save(id, rows(1, 4), 1, '旧代');
        await switchHistory(id, rows(1, 4), 1, '当前代');
        const view = mountHistoryView(id);
        window.historyView = view;
        await view.ensureCacheHydrated();
        check(view.canExportHistoryArchive(), '旧代存在时允许导出');
    }""")
    assert other.evaluate("cache.remove('导出前被另一标签删除')")
    assert not page.evaluate("historyView.exportHistoryArchive()"), "删除后不导出过期快照"
    assert not page.evaluate("historyView._archiveState.archiveAvailable")
    page.evaluate("historyView.destroy()")


def check_archive_anchor(page):
    for width in (320, 360, 390):
        page.set_viewport_size({"width": width, "height": 640})
        page.evaluate("""async width => {
            const id = '窄屏历史 ' + width;
            await save(id, rows(1, 20), 1, '当前');
            const view = mountHistoryView(id);
            window.historyAnchorView = view;
            await view.ensureCacheHydrated();
            view._setCacheIssue('storage');
            await nextFrame();
        }""", width)
        page.wait_for_function("""() => {
            const view = historyAnchorView;
            const box = view.streamWrap;
            return !view.cacheNotice.hidden && box.scrollHeight - box.scrollTop - box.clientHeight <= 2 && view.autoFollow;
        }""")
        page.evaluate("""async () => {
            const view = historyAnchorView;
            view.hostEl.style.height = '330px';
            const scroll = view.streamWrap;
            scroll.scrollTop = Math.floor(scroll.scrollHeight / 3);
            await nextFrame();
            const edge = scroll.getBoundingClientRect().top;
            const anchor = [...view.stream.querySelectorAll('.acp-msg-row')].find(node => node.getBoundingClientRect().top >= edge);
            const top = anchor.getBoundingClientRect().top;
            view._setCacheIssue();
            await nextFrame();
            check(view.cacheNotice.hidden && !view.autoFollow && Math.abs(anchor.getBoundingClientRect().top - top) <= 2,
                '窄屏阅读中移除缓存提示时保留原锚点');
            view.destroy();
        }""")


def check_history_quota(page, context, origin):
    cdp = context.new_cdp_session(page)
    cdp.send("Storage.overrideQuotaForOrigin", {"origin": origin, "quotaSize": 1})
    try:
        page.evaluate("""async () => {
            const view = mountHistoryView('浏览器存储配额');
            window.historyView = view;
            const events = [env(1, { type: 'user_message', text: '配'.repeat(200000) })];
            feed(view, [begin(0, 1, '配额代次'), ...events, end(1, '配额代次')]);
            await Promise.allSettled(view._cacheWrites);
            check(!view.cacheNotice.hidden && view.cacheNotice.textContent.includes('could not be saved'),
                '浏览器实际拒绝写入时提示本机未保存');
            check(view.lastSeq === 1 && !(await cache.load(view.sessionId)), '配额失败不影响实时对话或残留半页');
            const large = mountHistoryView('超出重试窗口');
            window.quotaLarge = large;
            const row = env(1, { type: 'user_message', text: '大附件',
                attachments: [{ name: '附件', data_b64: 'x'.repeat(4 * 1024 * 1024) }] });
            feed(large, [begin(0, 1, '配额代次'), row, end(1, '配额代次')]);
            await Promise.allSettled(large._cacheWrites);
            check(large.cacheNotice.textContent.includes('records: 1'), '重试窗口吃不下时标出缺失序号');
        }""")
    finally:
        cdp.send("Storage.overrideQuotaForOrigin", {"origin": origin})
        cdp.detach()
    page.evaluate("""async () => {
        const view = historyView;
        feed(view, rows(2, 3));
        view._scheduleCacheFlush(true);
        await Promise.allSettled(view._cacheWrites);
        const cached = await cache.load(view.sessionId);
        check(view.cacheNotice.hidden && cached.events.map(e => e.seq).join() === '1,2,3', '配额恢复后补写第一条和新数据');
        view.destroy();
        const large = quotaLarge;
        feed(large, rows(2, 3));
        large._scheduleCacheFlush(true);
        await Promise.allSettled(large._cacheWrites);
        check(!large.cacheNotice.hidden && large.cacheNotice.textContent.includes('records: 1'), '后续成功不清除旧缺失');
        large.destroy();
        const reopened = mountHistoryView('超出重试窗口');
        await reopened.ensureCacheHydrated();
        check(reopened.cacheNotice.textContent.includes('records: 1'), '重新打开能看见无法补齐的范围');
        reopened.destroy();
    }""")


def main():
    source = Path(__file__).resolve().parents[1] / "web" / "src"
    handler = partial(HistoryHandler, directory=source)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server, sync_playwright() as pw:
        server.history = {
            '有两处缺口': {'epoch': '同一代次', 'floor': 999, 'end': 1006},
            '另一处清掉缓存': {'epoch': '缓存淘汰代次', 'floor': 55, 'end': 55},
            '本机独有的历史': {'epoch': '容量历史代次', 'floor': 385, 'end': 480},
            '并发写入的旧段': {'epoch': '并发旧段', 'floor': 100, 'end': 110, 'started': Event(), 'release': Event()},
        }
        Thread(target=server.serve_forever, daemon=True).start()
        browser = pw.chromium.launch(executable_path=os.getenv("CHROMIUM_BIN"))
        context = browser.new_context()
        errors = []
        origin = f"http://127.0.0.1:{server.server_port}"

        def open_tab(browser_context=context):
            page = browser_context.new_page()
            page.on("pageerror", lambda error: errors.append(error))
            page.goto(f"{origin}/body.html")
            page.evaluate("""async () => {
                const { AcpHistoryCache } = await import('./js/acp_view.js');
                window.cache = new AcpHistoryCache();
                window.AcpHistoryCache = AcpHistoryCache;
                window.dbName = 'omt_acp_history_v1';
                window.request = req => new Promise((resolve, reject) => {
                    req.onsuccess = () => resolve(req.result);
                    req.onerror = () => reject(req.error);
                });
                window.check = (condition, label) => { if (!condition) throw Error(label); };
                window.env = (seq, event) => ({ v: 1, seq, ts: seq, event });
                window.batch = (first, last) => Array.from({ length: last - first + 1 }, (_, i) =>
                    env(first + i, { type: 'agent_message_chunk', text: String(first + i) }));
                window.save = async (id, events, historyFloor, historyEpoch) => {
                    const record = { historyEpoch, historyFloor, events, lastSeq: events.at(-1).seq };
                    const checkpoint = await cache.subscriptionCheckpoint(id);
                    return checkpoint === null ? cache.confirmSubscription(id, checkpoint, record) : cache.save(id, record);
                };
                window.switchHistory = async (id, events, historyFloor, historyEpoch, restoredHistory) =>
                    cache.confirmSubscription(id, await cache.subscriptionCheckpoint(id),
                        { historyEpoch, historyFloor, restoredHistory, events, lastSeq: events.at(-1).seq });
            }""")
            return page

        page = open_tab()
        page.evaluate("""async () => {
            const open = indexedDB.open(dbName, 1);
            open.onupgradeneeded = () => {
                const store = open.result.createObjectStore('sessions', { keyPath: 'sessionId' });
                store.createIndex('updatedAt', 'updatedAt');
            };
            const db = await request(open);
            const tx = db.transaction('sessions', 'readwrite');
            await request(tx.objectStore('sessions').put({
                sessionId: '旧库', historyEpoch: 'a', lastSeq: 120, updatedAt: 1,
                events: [...batch(1, 119), env(120, { type: 'agent_thought_chunk', text: '旧内容' })],
            }));
            const huge = batch(1, 64);
            for (const row of huge) row.event.text = 'x'.repeat(136 * 1024);
            await request(tx.objectStore('sessions').put({ sessionId: '超限旧库', historyEpoch: '原始旧库',
                historyFloor: 65, lastSeq: 64, updatedAt: 1, events: huge }));
            check(await cache.load('旧库') === null, '旧标签页阻塞升级时首屏查询仍能结束');
            db.close();
            check(await cache.load('旧库') === null && !cache._db.objectStoreNames.contains('sessions'),
                '升级后废弃未压缩存储，不把旧记录作为当前会话');
            check(await cache.load('超限旧库') === null, '超限的旧库同样重建');
            const fresh = [...batch(1, 119), env(120, { type: 'agent_thought_chunk', text: '来自设备' })];
            await save('旧库', fresh, 1, 'a');
            await cache.saveDetails('旧库', 'a', [fresh.at(-1)]);
            await save('旧库', batch(121, 122), 1, 'a');
            const tail = await cache.load('旧库');
            check(tail.events.length === 96 && tail.events[0].seq === 27, '首次只读连续尾页');
            check(tail.lastSeq === 122 && !tail.events.at(-3).event.text, '追加后保留思考摘要');
            const [detail] = await cache.loadDetails('旧库', 'a', [120]);
            check(detail.event.text === '来自设备', '按需保存重取的详情');
            check(await save('会话', batch(201, 300), 1, 'a'), '保存尾页');
            check(await save('会话', batch(1, 100), 1, 'a'), '保存不相邻的早期页');
            const older = await cache.loadBefore('会话', 'a', 205, 96);
            check(older.length === 4 && older[0].seq === 201 && older.at(-1).seq === 204, '不越过缺口');
        }""")

        other = open_tab()
        other.evaluate("""async () => {
            check(await save('会话', batch(101, 200), 1, 'a'), '在另一标签页补齐中间页');
            check(await save('会话', batch(301, 330), 1, 'a'), '另一标签页追加实时事件');
        }""")
        page.evaluate("""async () => {
            await save('会话', [env(201, { type: 'agent_message_chunk', text: '延迟送达' })], 1, 'a');
            const tail = await cache.load('会话');
            check(tail.lastSeq === 330 && tail.events[0].seq === 235 && tail.localFloor === 1,
                '旧标签页保存不会丢掉未读页或回退游标');
            const older = await cache.loadBefore('会话', 'a', 235, 96);
            check(older.length === 96 && older[0].seq === 139 && older[62].event.text === '201',
                '合并缺口且不覆盖原有记录');
            const failed = env(332, { type: 'user_message', text: 1n });
            check(await save('会话', [...batch(331, 331), failed], 1, 'a').then(() => false, e => e instanceof TypeError), '拒绝无法编码的记录');
            check((await cache.load('会话')).lastSeq === 330, '事务回滚未写完的一页');
            await switchHistory('会话', batch(1, 3), 1, 'b');
            check(!(await cache.loadBefore('会话', 'a', 200, 96)).length, '不同版本不能混读');
        }""")
        assert not other.evaluate("save('会话', batch(330, 333), 1, 'a')"), "旧标签页不能覆盖新历史"
        assert page.evaluate("switchHistory('会话', batch(5, 7), 1, 'c')"), "新代次写入"
        assert not other.evaluate("save('会话', batch(334, 335), 1, 'a')"), "多次换代后首个标签页仍不能覆盖新历史"

        page.evaluate("""async () => {
            const question = { header: '选择', multiSelect: true, question: '范围', options: ['一', '二'] };
            const first = env(1, { type: 'tool_call', turn_id: 't', tool_call_id: 'k', title: '查看',
                kind: 'read', status: 'in_progress', raw_input: { path: '正文' }, locations: [{ path: '正文' }] });
            const second = env(2, { type: 'tool_call_update', tool_call_id: 'k', status: 'completed',
                raw_output: '输出', content: [{ type: 'text', text: '内容' }] });
            const thought = env(3, { type: 'agent_thought_chunk', turn_id: 't', text: '过程' });
            const questions = [question, { questions: [question] }].map((raw_input, i) =>
                env(i + 4, { type: 'tool_call', raw_input, raw_output: '结果' }));
            const remote = env(6, { type: 'agent_thought_chunk', detail_deferred: true });
            await save('工具', [first, second, thought, ...questions, remote], 1, 'c');
            const { events } = await cache.load('工具');
            check(events.every(e => e.event.detail_deferred && !e.event.raw_output
                && !e.event.content && !e.event.locations && !e.event.text), '历史摘要不含正文');
            check(!events[0].event.raw_input && events[0].event.kind === 'read'
                && events[1].event.status === 'completed', '保留工具状态，隐藏非提问输入');
            for (const { seq, event } of questions) {
                const summary = events[seq - 1].event;
                check(summary.interactive && JSON.stringify(summary.raw_input) === JSON.stringify(event.raw_input),
                    '完整保留提问选项、标题和多选状态');
            }
            check(!(await cache.loadDetails('工具', 'c', [1, 2, 3])).length, '未展开前只写入摘要');
            await cache.saveDetails('工具', 'c', [first, second, thought]);
            const details = await cache.loadDetails('工具', 'c', [3, 1, 2, 3, 6]);
            check(JSON.stringify(details) === JSON.stringify([first, second, thought]), '按序返回指定完整正文');
            const body = env(6, { type: 'agent_thought_chunk', text: '补回' });
            check(!await cache.saveDetails('工具', '旧版本', [body]), '拒绝过期详情');
            check(await cache.saveDetails('工具', 'c', [body]), '按需补写详情');
            await save('工具', events, 1, 'c');
            check((await cache.loadDetails('工具', 'c', [6]))[0].event.text === '补回', '保存摘要不清空详情');
            await cache.remove('工具');
            check(!await cache.load('工具') && !await cache.saveDetails('工具', 'c', [body]), '删除后不复活');
            await save('工具', batch(7, 7), 1, 'd');
            check(!(await cache.loadBefore('工具', 'd', 7, 96)).length
                && !(await cache.loadDetails('工具', 'd', [1, 6])).length, '复用会话标识时没有残留摘要或正文');
        }""")

        page.evaluate("""async () => {
            await save('关闭中', batch(1, 1), 1, 'c');
            const writing = cache.save('关闭中', { historyEpoch: 'c', events: batch(2, 100), lastSeq: 100 });
            await cache.close();
            check(await writing && (await cache.load('关闭中')).lastSeq === 100, '关闭时等待已提交的写入');
            await Promise.all([save('并发', batch(97, 192), 1, 'c'), save('并发', batch(1, 96), 1, 'c')]);
            check((await cache.load('并发')).localFloor === 1
                && (await cache.loadBefore('并发', 'c', 97, 96)).length === 96, '同一轮并发写入两页');
            const thought = (seq, text) => env(seq, { type: 'agent_thought_chunk', text });
            const events = [thought(1, '本地独有'), thought(2, '中'.repeat(1500000)), ...batch(3, 101)];
            await save('预算', events, 2, 'a');
            await cache.saveDetails('预算', 'a', events.slice(0, 2));
            const details = await cache.loadDetails('预算', 'a', [1, 2]);
            const tail = await cache.load('预算');
            check(details.length === 2 && details[0].seq === 1 && details[1].event.text.length === 1500000,
                '设备下界内的正文过 4 MiB 仍保留');
            check(tail.historyFloor === 2 && tail.localFloor === 1 && tail.events.length === 96, '优先保留尾页');
            const large = batch(1, 106);
            for (const row of large) row.event.text = '字'.repeat(16000);
            await save('长消息', large, 1, 'a');
            const kept = await cache.load('长消息');
            check(kept.localFloor === 1 && kept.events.length === 96, '尾页和早期已保存消息都可以读取');
            await save('旧端', batch(1, 2010), 0, 'a');
            check((await cache.load('旧端')).localFloor === 1, '旧端历史也按字节预算保留已保存消息');
            await save('预算', batch(102, 102), 102, 'a');
            check((await cache.loadDetails('预算', 'a', [2]))[0]?.event.text.length === 1500000,
                '设备下界移过较大正文后仍能离线读取');
        }""")
        check_history_view(page)
        check_history_gaps(page)
        check_history_read_after_device_reply(page, other, server.history['并发写入的旧段'])
        check_live_history_floor(page)
        capacity_context = browser.new_context()
        capacity_page = open_tab(capacity_context)
        capacity_page.evaluate("window.cache = new AcpHistoryCache(null, null, {maxBytes: 48 * 1024})")
        setup_history_view(capacity_page)
        check_history_capacity(capacity_page)
        capacity_context.close()
        check_history_archives(page)
        check_history_interrupted(page, other)
        check_late_missing_range(page, other)
        check_archive_state_changes(page, other)
        check_archive_anchor(page)
        mixed_context = browser.new_context()
        check_history_upgrade(open_tab(mixed_context), open_tab(mixed_context))
        mixed_context.close()
        quota_context = browser.new_context(viewport={"width": 360, "height": 640})
        quota_page = open_tab(quota_context)
        setup_history_view(quota_page)
        quota_page.evaluate("document.documentElement.classList.add('theme-light')")
        check_history_quota(quota_page, quota_context, origin)
        quota_context.close()
        page.evaluate("""async () => {
            let result;
            for (let i = 0; i <= 64; i++) {
                result = await save('独有会话' + i, batch(1, 1), 2, '独有历史');
                if (result.error) break;
            }
            check(!result.error && await cache.load('独有会话64'), '会话超限时仍能写入新会话');
            const count = await request(cache._db.transaction('heads').objectStore('heads').count());
            check(count === 64 && !await cache.load('独有会话0'), '总会话数达到上限后淘汰最早写入的会话');
        }""")
        other.evaluate("request(indexedDB.deleteDatabase(dbName))")
        assert not page.evaluate("cache.load('本机独有的历史')"), "跨标签页清理后本地历史仍存在"
        assert not page.evaluate("cache.exportArchives('多次重启历史')"), "跨标签页清理后旧代归档仍存在"
        browser.close()
        server.shutdown()
        assert not errors, errors
        print("通过：真实 Chromium 和 IndexedDB 分页、历史缺口、续传、锚点、保留窗口与存储配额")


if __name__ == "__main__":
    main()
