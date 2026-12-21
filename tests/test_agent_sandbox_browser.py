#!/usr/bin/env python3
"""Offline Chromium contract test for the Agent execution boundary.

All HTTPS requests are intercepted locally. No omts, credentials or provider
are used. Run: python3 tests/test_agent_sandbox_browser.py
"""
import asyncio
import base64
import hashlib
import re
from pathlib import Path

from playwright.async_api import async_playwright


ROOT = Path(__file__).resolve().parents[1]


async def main():
    async with async_playwright() as playwright:
        browser = await playwright.chromium.launch(headless=True)
        page = await browser.new_page()
        leaked_urls = []

        async def route(request):
            url = request.request.url
            if url.endswith("/sandbox.js"):
                await request.fulfill(
                    content_type="text/javascript",
                    body=(ROOT / "web/src/js/agent/sandbox.js").read_text(),
                )
            elif "/leak" in url:
                leaked_urls.append(url)
                await request.fulfill(
                    content_type="text/javascript",
                    body="export const leaked=true;",
                )
            else:
                bootstrap = re.search(
                    r"const FRAME_BOOTSTRAP = `([^`]+)`;",
                    (ROOT / "web/src/js/agent/sandbox.js").read_text(),
                ).group(1)
                bootstrap_hash = base64.b64encode(
                    hashlib.sha256(bootstrap.encode()).digest()
                ).decode()
                await request.fulfill(
                    content_type="text/html",
                    body=(
                        """<!doctype html><meta http-equiv="Content-Security-Policy" """
                        """content="default-src 'self'; script-src 'self' blob:; """
                        """worker-src 'self' blob: data:; frame-src 'self' blob:; """
                        """connect-src 'self' https:;">sandbox test"""
                    ).replace(
                        "script-src 'self' blob:",
                        "script-src 'self' blob: 'sha256-" + bootstrap_hash + "'",
                    ),
                )

        await page.route("**/*", route)
        await page.goto("https://sandbox.example/")

        result = await page.evaluate(
            """async()=>{
                const {Sandbox}=await import('/sandbox.js');
                const s=new Sandbox({onCall:async(name,args)=>({name,args})});
                const out={};
                try{
                    out.compute=await s.run('return 6*7');
                    out.rpc=await s.run('return await sdk.call("session_list", {foo:1})');
                    out.idb=await s.run('try { indexedDB.open("omt_agent"); return "allowed"; } catch(e){return e.name;}');
                    out.network=await s.run('try {await import("https://sandbox.example/leak?secret=probe");return "allowed";}catch(e){return "blocked";}');
                    out.plugin=await s.loadPlugins(['definePlugin({name: "demo", tools: [{name: "list", run: async(args,sdk)=>sdk.call("session_list", args)}]});'],5000,'demo-grant');
                    out.pluginResult=await s.callPlugin('demo','list',{from:'plugin'},5000,'demo-grant');
                    out.concurrent=await Promise.all([s.run('await sdk.sleep(20); return 1'),s.run('return 2')]);
                    const counter='let count=0; definePlugin({name: "counter", tools: [{name: "next", run: () => ++count}]});';
                    await s.loadPlugins([counter],5000,'counter-grant');
                    await s.loadPlugins([counter],5000,'other-counter-grant');
                    out.first=await s.callPlugin('counter','next',{},5000,'counter-grant');
                    out.otherFirst=await s.callPlugin('counter','next',{},5000,'other-counter-grant');
                    try { await s.callPlugin('demo','list',{},5000,'counter-grant'); }
                    catch(e) { out.wrongWorker=e.message; }
                    await s.run('return 0');
                    out.second=await s.callPlugin('counter','next',{},5000,'counter-grant');
                    try { await s.run('return )'); } catch(e) { out.syntaxError=true; }
                    out.afterError=await s.run('return 42');
                    out.parent=await s.run('return typeof window+":"+typeof document');
                    const frame=s.frame();
                    s.terminate();
                    out.unloaded=s.ended(frame)&&!document.querySelector('iframe');
                    try { await s.callPlugin('demo','list',{},5000,'demo-grant'); }
                    catch(e) { out.afterUnload=e.message; }
                }finally{s.terminate();}
                return out;
            }"""
        )
        print("Agent sandbox:", result)
        assert result["compute"] == 42
        assert result["concurrent"] == [1, 2]
        assert [result["first"], result["second"]] == [1, 2]
        assert result["otherFirst"] == 1
        assert "unknown plugin tool demo/list" in result["wrongWorker"]
        assert result["syntaxError"] and result["afterError"] == 42
        assert result["rpc"]["name"] == "session_list"
        assert result["idb"] == "SecurityError"
        assert result["network"] == "blocked" and leaked_urls == []
        assert result["parent"] == "undefined:undefined"
        assert result["plugin"][0]["name"] == "demo"
        assert result["pluginResult"]["args"] == {"from": "plugin"}
        assert result["unloaded"] and "No plugins loaded" in result["afterUnload"]
        assert await page.locator("iframe").count() == 0
        await browser.close()


asyncio.run(main())
