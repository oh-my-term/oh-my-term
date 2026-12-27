import test from "node:test";
import assert from "node:assert/strict";
import { setImmediate } from "node:timers/promises";
import { install } from "../claude_turns.mjs";

class Stream {
    events = [];
    push(value) {
        if (this.resolve) {
            this.resolve({ value });
            this.resolve = null;
        } else this.events.push(value);
    }
    end() { this.resolve?.({ done: true }); }
    [Symbol.asyncIterator]() {
        return { next: () => this.events.length
            ? Promise.resolve({ value: this.events.shift() })
            : new Promise(resolve => { this.resolve = resolve; }) };
    }
}

class Agent {
    background = [];
    foreground = [];
    client = { sessionUpdate: ({ update }) => this.background.push(update) };
    sdk = new Stream();
    async createSession(params) {
        this.options = params._meta.claudeCode.options;
        this.sessions = { s: { input: new Stream(), query: this.sdk[Symbol.asyncIterator]() } };
        return { sessionId: "s" };
    }
    async prompt({ sessionId, text }) {
        const { input, query } = this.sessions[sessionId];
        input.push({ message: { content: [{ type: "text", text }] } });
        for (;;) {
            const { value } = await query.next();
            if (value.type === "result") return value.result;
            this.foreground.push(value);
        }
    }
    send(text) { return this.prompt({ sessionId: "s", text }); }
    result(result) { this.sdk.push({ type: "result", result }); }
}
install(Agent);

test("idle completions and a late background turn cannot complete the next prompt", async () => {
    const agent = new Agent();
    await agent.createSession({});
    assert.equal(agent.options.extraArgs["replay-user-messages"], null);
    for (let i = 0; i < 4; i++) {
        agent.sdk.push({ type: "system", subtype: "task_notification" });
        agent.result("old" + i);
    }
    await setImmediate();
    assert.equal(agent.background.length, 4);
    let done = false;
    const answer = agent.send("go").then(value => { done = true; return value; });
    const { uuid } = agent.sessions.s.input.events[0];
    agent.sdk.push({ type: "stream_event", text: "stale" });
    agent.sdk.push({ type: "user", isReplay: true, uuid: "other" });
    agent.result("late");
    await setImmediate();
    assert.equal(done, false);
    assert.deepEqual(agent.foreground, []);
    assert.equal(new Set(agent.background.map(u => u._meta.omtBackground)).size, 5);
    agent.sdk.push({ type: "stream_event", text: "new" });
    agent.sdk.push({ type: "user", isReplay: true, uuid });
    agent.sdk.push({ type: "assistant", tool: "test" });
    agent.result("actual");
    assert.equal(await answer, "actual");
    assert.deepEqual(agent.foreground, [{ type: "stream_event", text: "new" }, { type: "assistant", tool: "test" }]);
});

test("matched submit streams before replay, next local command gets its own result", async () => {
    const agent = new Agent();
    await agent.createSession({});
    const answer = agent.send("go");
    await agent.options.hooks.UserPromptSubmit[0].hooks[0]({ prompt: "go" });
    agent.sdk.push({ type: "system", subtype: "init" });
    agent.sdk.push({ type: "stream_event", text: "early" });
    await setImmediate();
    assert.equal(agent.foreground.at(-1).text, "early");
    await assert.rejects(agent.send("duplicate"), /in progress/);
    agent.result("first");
    assert.equal(await answer, "first");
    const local = agent.send("/cost");
    agent.sdk.push({ type: "user", isReplay: true, message: { content: "<local-command-stdout>ok" } });
    agent.result("local");
    assert.equal(await local, "local");
    const aborted = agent.send("cancel");
    agent.sessions.s.cancelled = true;
    agent.result("stopped");
    assert.equal(await aborted, "stopped");
    const interrupted = agent.send("last");
    agent.sdk.end();
    await assert.rejects(interrupted, /stream closed/);
});

test("real SDK 0.16.2 task lifecycle uses structured launch and notification fields", async () => {
    const agent = new Agent();
    await agent.createSession({});

    // Replayed user messages and unrelated tool results must not keep the session awake.
    agent.sdk.push({
        type: "user", isReplay: true, uuid: "old",
        tool_use_result: { backgroundTaskId: "replayed-bg" },
    });
    agent.sdk.push({
        type: "user",
        tool_use_result: { stdout: "ok", stderr: "", code: 0, backgroundTaskId: "" },
    });
    agent.sdk.push({
        type: "user",
        tool_use_result: { status: "async_launched", isAsync: false, agentId: "not-async" },
    });
    agent.sdk.push({ type: "system", subtype: "task_notification", status: "completed" });
    await setImmediate();
    assert.equal(agent.background.length, 0);

    // Background Bash launch: type=user with tool_use_result.backgroundTaskId.
    agent.sdk.push({
        type: "user",
        tool_use_result: { stdout: "", stderr: "", code: 0, interrupted: false, backgroundTaskId: "bg-123" },
    });
    // Async subagent launch: status=async_launched, isAsync=true, agentId.
    agent.sdk.push({
        type: "user",
        tool_use_result: {
            isAsync: true, status: "async_launched", agentId: "agent-9",
            description: "background work", prompt: "go", outputFile: "/tmp/out",
        },
    });
    await setImmediate();
    const starts = agent.background.map(u => u._meta?.omtBackgroundTask).filter(Boolean);
    assert.deepEqual(starts, [
        { task_id: "bg-123", state: "started" },
        { task_id: "agent-9", state: "started", kind: "child", description: "background work" },
    ]);
    assert.ok(agent.background.every(u => u.sessionUpdate === "session_info_update"));

    // Real task_notification completion fields.
    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "bg-123", status: "completed" });
    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "agent-9", status: "failed" });
    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "other", status: "stopped" });
    await setImmediate();
    assert.deepEqual(
        agent.background.map(u => u._meta?.omtBackgroundTask).filter(Boolean),
        [
            { task_id: "bg-123", state: "started" },
            { task_id: "agent-9", state: "started", kind: "child", description: "background work" },
            { task_id: "bg-123", state: "completed" },
            { task_id: "agent-9", state: "failed" },
            { task_id: "other", state: "stopped" },
        ],
    );

    // Autonomous completion reply is forwarded exactly once with its own background marker.
    agent.result("background done");
    await setImmediate();
    const replies = agent.background.filter(u => u.sessionUpdate === "agent_message_chunk");
    assert.equal(replies.length, 1);
    assert.equal(replies[0].content.text, "background done");
    assert.match(replies[0]._meta.omtBackground, /^[0-9a-f-]{36}$/);
    assert.equal(agent.foreground.length, 0);
});

test("launch and completion metadata are emitted before foreground routing", async () => {
    const agent = new Agent();
    await agent.createSession({});
    const answer = agent.send("go");
    await agent.options.hooks.UserPromptSubmit[0].hooks[0]({ prompt: "go" });
    agent.sdk.push({ type: "system", subtype: "init" });
    agent.sdk.push({
        type: "user",
        tool_use_result: { backgroundTaskId: "bg-live" },
    });
    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "bg-live", status: "completed" });
    agent.result("foreground ok");
    assert.equal(await answer, "foreground ok");
    const lifecycle = agent.background.map(u => u._meta?.omtBackgroundTask).filter(Boolean);
    assert.deepEqual(lifecycle, [
        { task_id: "bg-live", state: "started" },
        { task_id: "bg-live", state: "completed" },
    ]);
});

test("side questions use the current provider and an isolated read-only fork", async () => {
    class SideAgent {
        async createSession() {
            const query = { supportedCommands: async () => [{name: "btw"}], next: () => new Promise(() => {}) };
            this.sessions = { s: { input: new Stream(), query } };
            return { sessionId: "s" };
        }
    }
    let invocation;
    install(SideAgent, async function* (params) {
        invocation = params;
        yield { type: "result", result: "answer" };
    });
    const a = new SideAgent();
    await a.createSession({cwd: "/project", _meta: {claudeCode: {options: {extraArgs: {settings: "provider"}}}}});
    const commands = await a.sessions.s.query.supportedCommands();
    assert.deepEqual(commands.map(c => c.name), ["btw"]);
    const request = { sessionId: "s", question: "why?", model: "test" };
    const answer = a.extMethod("_omt/btw", request);
    await assert.rejects(a.extMethod("_omt/btw", request), /unavailable/);
    assert.deepEqual(await answer, {answer: "answer"});
    const { options, prompt } = invocation;
    assert.equal(prompt, "why?");
    assert.equal(options.resume, "s");
    assert.equal(options.model, "test");
    assert.equal(options.extraArgs.settings, "provider");
    assert.equal(options.forkSession, true);
    assert.equal(options.persistSession, false);
    assert.deepEqual(options.tools, []);
    assert.equal(options.strictMcpConfig, true);
    assert.equal(a.sessions.s.asking, false);
});

test("proxied /btw uses current progress without replaying tools and retries DSML once", async () => {
    class A {}
    const calls = [];
    const dsml = '\n\n<｜DSML｜calls>\n<｜DSML｜invoke name="Bash">';
    const outputs = [dsml, "  progress report  ", dsml, dsml];
    install(A, async function* (req) {
        calls.push(req);
        yield { type: "result", result: outputs.shift() };
    });
    const agent = new A();
    agent.sessions = { s: { sideOptions: { cwd: "/project" }, currentQuestion: () => "continue" } };
    const req = { sessionId: "s", question: "progress?", proxy: true, model: "deepseek",
        context: { plan: [["completed", "build"]], messages: [] } };
    assert.deepEqual(await agent.extMethod("_omt/btw", req), { answer: "progress report" });
    assert.equal(calls.length, 2);
    await assert.rejects(agent.extMethod("_omt/btw", req), /No tool ran/);
    assert.equal(calls.length, 4);
    for (const {prompt, options} of calls) {
        assert.match(prompt, /completed.*build.*continue/);
        assert.match(prompt, /progress\?/);
        assert.equal(options.resume, undefined);
        assert.equal(options.model, "deepseek");
        assert.equal(options.persistSession, false);
        assert.deepEqual(options.tools, []);
    }
    assert.equal(agent.sessions.s.asking, false);
});

test("stop targets a live SDK task in its own session only", async () => {
    const agent = new Agent();
    await agent.createSession({});
    const stopped = [];
    agent.sessions.s.query.stopTask = async id => stopped.push(id);
    agent.sdk.push({type:"user", message:{content:[{type:"tool_result",tool_use_id:"call1"}]},
        tool_use_result:{backgroundTaskId:"worker"}});
    await setImmediate();
    assert.deepEqual(agent.background[0]._meta.omtBackgroundTask,
        {task_id:"worker", state:"started", can_stop:true, tool_call_id:"call1"});
    const stop = sessionId => agent.extMethod("_omt/stop_task", {sessionId, taskId:"worker"});
    await assert.rejects(stop("other"), /unavailable/);
    await stop("s");
    assert.deepEqual(agent.background.at(-1)._meta.omtBackgroundTask, {task_id:"worker", state:"stopped"});
    await assert.rejects(stop("s"), /unavailable/);
    agent.sdk.push({type:"system", subtype:"task_notification", task_id:"worker", status:"stopped"});
    await setImmediate();
    await assert.rejects(stop("s"), /unavailable/);
    assert.deepEqual(stopped, ["worker"]);
});

test("only the foreground assistant reports a resolved model once per turn", async () => {
    const agent = new Agent();
    await agent.createSession({});
    const result = agent.send("go");
    agent.sdk.push({type:"user", isReplay:true, uuid:agent.sessions.s.input.events[0].uuid});
    for (const [model, parent_tool_use_id] of [["claude-haiku-4-5", "child"], ["<synthetic>"], ["claude-opus-4-6"], ["claude-opus-4-6"]]) {
        agent.sdk.push({type:"assistant", message:{model}, parent_tool_use_id});
    }
    agent.result("done");
    await result;
    assert.deepEqual(agent.background.map(e => e._meta.omtResponseModel), ["claude-opus-4-6"]);
});

test("resumed async subagents via SendMessage are tracked as active tasks", async () => {
    const agent = new Agent();
    await agent.createSession({});
    // Replayed or failed resumes must be ignored.
    agent.sdk.push({
        type: "user",
        isReplay: true,
        tool_use_result: { success: true, message: "Resuming old", resumedAgentId: "old-agent" },
    });
    agent.sdk.push({
        type: "user",
        tool_use_result: { success: false, message: "Not found", resumedAgentId: "missing-agent" },
    });
    agent.sdk.push({
        type: "user",
        message: { content: [{ type: "tool_result", tool_use_id: "call-resume" }] },
        tool_use_result: {
            success: true,
            message: "Resuming agent a701221",
            resumedAgentId: "a7012213817af8484",
            revivedAgentId: "a7012213817af8484",
        },
    });
    await setImmediate();
    assert.deepEqual(
        agent.background.map(u => u._meta?.omtBackgroundTask).filter(Boolean),
        [{
            task_id: "a7012213817af8484",
            state: "started",
            kind: "child",
            description: "Resuming agent a701221",
            tool_call_id: "call-resume",
        }],
    );
    assert.ok(agent.sessions.s.activeTasks.has("a7012213817af8484"));

    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "a7012213817af8484", status: "completed" });
    await setImmediate();
    assert.equal(agent.sessions.s.activeTasks.size, 0);
});

test("autonomous background turn emits start/end and canUseTool closes post-notification race", async () => {
    const events = [];
    class PermAgent {
        client = {
            sessionUpdate: async ({ update }) => {
                events.push(["update", update]);
            },
        };
        sdk = new Stream();
        canUseTool(sessionId) {
            return async (toolName) => {
                events.push(["perm", sessionId, toolName]);
                return { behavior: "allow" };
            };
        }
        async createSession(params) {
            this.options = params._meta.claudeCode.options;
            this.toolCheck = this.canUseTool("s");
            this.sessions = { s: { input: new Stream(), query: this.sdk[Symbol.asyncIterator]() } };
            return { sessionId: "s" };
        }
        async prompt({ sessionId, text }) {
            const { input, query } = this.sessions[sessionId];
            input.push({ message: { content: [{ type: "text", text }] } });
            for (;;) {
                const { value } = await query.next();
                if (value.type === "result") return value.result;
            }
        }
    }
    install(PermAgent);
    const agent = new PermAgent();
    await agent.createSession({});

    // Purely idle session: canUseTool must NOT forge a background turn.
    await agent.toolCheck("Bash");
    assert.deepEqual(events, [["perm", "s", "Bash"]]);
    events.length = 0;

    // Stopped task does NOT arm awaitingBackgroundTurn either.
    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "t-stop", status: "stopped" });
    await setImmediate();
    events.length = 0;
    await agent.toolCheck("Bash");
    assert.deepEqual(events, [["perm", "s", "Bash"]]);
    events.length = 0;

    // Completed task while idle: canUseTool racing ahead of assistant emits omtBackgroundTurn: started first.
    agent.sdk.push({ type: "system", subtype: "task_notification", task_id: "t-done", status: "completed" });
    await setImmediate();
    events.length = 0;
    await agent.toolCheck("Bash");
    assert.equal(events.length, 2);
    assert.equal(events[0][0], "update");
    const started = events[0][1]._meta?.omtBackgroundTurn;
    assert.equal(started?.state, "started");
    assert.match(started?.turn_id, /^[0-9a-f-]{36}$/);
    assert.deepEqual(events[1], ["perm", "s", "Bash"]);

    // Subsequent assistant/result reuse the same background turn id and close it on result.
    events.length = 0;
    agent.sdk.push({ type: "assistant", message: { content: [{ type: "text", text: "checking" }] } });
    agent.sdk.push({ type: "result", result: "all done" });
    await setImmediate();
    assert.equal(events.length, 2);
    assert.equal(events[0][1].sessionUpdate, "agent_message_chunk");
    assert.equal(events[0][1]._meta.omtBackground, started.turn_id);
    assert.deepEqual(events[1][1]._meta.omtBackgroundTurn, { turn_id: started.turn_id, state: "completed" });
});

test("TaskStop and TaskOutput terminal tool results clear activeTasks and stopTask reconciles gone tasks", async () => {
    const agent = new Agent();
    await agent.createSession({});
    agent.sessions.s.query.stopTask = async id => {
        if (id === "zombie1") throw new Error("Task zombie1 not found");
        throw new Error("network timeout");
    };
    agent.sdk.push({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "c1" }] },
        tool_use_result: { backgroundTaskId: "b9c2bea" } });
    agent.sdk.push({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "c2" }] },
        tool_use_result: { backgroundTaskId: "b9d4719" } });
    agent.sdk.push({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "c3" }] },
        tool_use_result: { backgroundTaskId: "zombie1" } });
    agent.sdk.push({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "c4" }] },
        tool_use_result: { backgroundTaskId: "real-err" } });
    await setImmediate();
    assert.equal(agent.sessions.s.activeTasks.size, 4);

    // Claude's own TaskStop result must clear activeTasks without waiting for system.task_notification.
    agent.sdk.push({
        type: "user",
        tool_use_result: {
            message: "Successfully stopped task: b9c2bea (sleep 999)",
            task_id: "b9c2bea",
            task_type: "local_bash",
        },
    });
    // TaskOutput observing a killed/completed task must clear activeTasks too.
    agent.sdk.push({
        type: "user",
        tool_use_result: {
            retrieval_status: "success",
            task: { task_id: "b9d4719", status: "killed" },
        },
    });
    await setImmediate();
    assert.equal(agent.sessions.s.activeTasks.has("b9c2bea"), false);
    assert.equal(agent.sessions.s.activeTasks.has("b9d4719"), false);

    // Stopping an already-gone task reconciles it as stopped instead of failing forever.
    await agent.extMethod("_omt/stop_task", { sessionId: "s", taskId: "zombie1" });
    assert.equal(agent.sessions.s.activeTasks.has("zombie1"), false);
    assert.deepEqual(agent.background.at(-1)._meta.omtBackgroundTask, { task_id: "zombie1", state: "stopped" });

    // Non-gone errors still surface so genuine failures are not masked.
    await assert.rejects(
        agent.extMethod("_omt/stop_task", { sessionId: "s", taskId: "real-err" }),
        /network timeout/,
    );
    assert.equal(agent.sessions.s.activeTasks.has("real-err"), true);
});

test("exposes Claude thinking depth (thought_level) across createSession, loadSession, live switch, and model change", async () => {
    const requests = [];
    class EffortAgent {
        background = [];
        client = { sessionUpdate: ({ update }) => this.background.push(update) };
        sdk = new Stream();
        async createSession(params) {
            this.lastOptions = params._meta.claudeCode.options;
            const query = Object.assign(this.sdk[Symbol.asyncIterator](), {
                supportedModels: async () => [
                    { value: "default", supportsEffort: true, supportedEffortLevels: ["low", "medium", "high", "xhigh", "max"] },
                    { value: "opus", supportsEffort: true, supportedEffortLevels: ["low", "medium", "high", "xhigh", "max"] },
                    { value: "legacy-haiku", supportsEffort: false },
                ],
                request: async (req) => {
                    requests.push(req);
                    return { subtype: "success" };
                },
            });
            this.sessions = { s: { input: new Stream(), query } };
            return {
                sessionId: "s",
                models: { currentModelId: "default", availableModels: [{ modelId: "default" }, { modelId: "legacy-haiku" }] },
                modes: { currentModeId: "default", availableModes: [{ id: "default" }] },
            };
        }
        async loadSession(params) {
            const r = await this.createSession({ _meta: params._meta });
            return { modes: r.modes, models: r.models };
        }
        async unstable_setSessionModel() {}
    }
    install(EffortAgent);

    const agent = new EffortAgent();
    const created = await agent.createSession({ _meta: { claudeCode: { options: { effort: "xhigh" } } } });
    assert.equal(created.configOptions.length, 1);
    assert.equal(created.configOptions[0].id, "thought_level");
    assert.equal(created.configOptions[0].category, "thought_level");
    assert.equal(created.configOptions[0].currentValue, "xhigh");
    assert.deepEqual(
        created.configOptions[0].options.map(o => o.value),
        ["low", "medium", "high", "xhigh", "max"],
    );

    // loadSession preserves configOptions even though claude-code-acp strips them.
    const loaded = await agent.loadSession({ sessionId: "s", _meta: { claudeCode: { options: { effort: "medium" } } } });
    assert.equal(loaded.configOptions[0].id, "thought_level");
    assert.equal(loaded.configOptions[0].currentValue, "medium");

    // setSessionConfigOption applies live via apply_flag_settings and emits config_option_update.
    const reply = await agent.setSessionConfigOption({ sessionId: "s", configId: "thought_level", value: "max" });
    assert.deepEqual(requests.at(-1), { subtype: "apply_flag_settings", settings: { effortLevel: "max" } });
    assert.equal(reply.configOptions[0].currentValue, "max");
    assert.equal(agent.background.at(-1).sessionUpdate, "config_option_update");
    assert.equal(agent.background.at(-1).configOptions[0].currentValue, "max");

    // Rejects unsupported thinking levels.
    await assert.rejects(
        agent.setSessionConfigOption({ sessionId: "s", configId: "thought_level", value: "ultra" }),
        /Unsupported thinking level/,
    );

    // Switching to a model with supportsEffort=false clears thought_level via config_option_update.
    await agent.unstable_setSessionModel({ sessionId: "s", modelId: "legacy-haiku" });
    assert.equal(agent.background.at(-1).sessionUpdate, "config_option_update");
    assert.deepEqual(agent.background.at(-1).configOptions, []);
});
