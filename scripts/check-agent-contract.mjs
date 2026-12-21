#!/usr/bin/env node
// Build-time contract verifier between Rust's BuiltinAcpAgent enum
// (crates/omt-common/src/acp_agents.rs) and the frontend icon/UI registry
// (web/src/js/acp_agents.js). Fails `make check` if a new built-in agent is
// added to Rust without a distinct frontend icon or vice versa.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');

function fail(msg) {
    console.error(`check-agent-contract: FAIL: ${msg}`);
    process.exit(1);
}

const rustPath = path.join(ROOT, 'crates/omt-common/src/acp_agents.rs');
const rustSrc = fs.readFileSync(rustPath, 'utf8');

const enumMatch = rustSrc.match(/pub enum BuiltinAcpAgent\s*\{([\s\S]*?)\}/);
if (!enumMatch) fail(`Could not find pub enum BuiltinAcpAgent in ${rustPath}`);
const variants = enumMatch[1]
    .split(',')
    .map(s => s.replace(/\/\/.*$/gm, '').trim())
    .filter(Boolean);
if (!variants.length) fail('BuiltinAcpAgent has no variants');

const allMatch = rustSrc.match(/pub const ALL_BUILTIN_ACP_AGENTS:\s*(?:&\[BuiltinAcpAgent\]|\[BuiltinAcpAgent;\s*\d+\])\s*=\s*&?\[([\s\S]*?)\];/);
if (!allMatch) fail(`Could not find ALL_BUILTIN_ACP_AGENTS in ${rustPath}`);
const allVariants = [...allMatch[1].matchAll(/BuiltinAcpAgent::([A-Z][A-Za-z0-9_]*)/g)].map(m => m[1]);
const missingFromAll = variants.filter(v => !allVariants.includes(v));
const extraInAll = allVariants.filter(v => !variants.includes(v));
if (missingFromAll.length || extraInAll.length || allVariants.length !== new Set(allVariants).size) {
    fail(`ALL_BUILTIN_ACP_AGENTS mismatch vs BuiltinAcpAgent enum (missing=[${missingFromAll.join(', ')}], extra=[${extraInAll.join(', ')}])`);
}

const rustSpecs = new Map();
for (const variant of variants) {
    const re = new RegExp(
        `Self::${variant}\\s*=>\\s*BuiltinAcpAgentSpec\\s*\\{([\\s\\S]*?)\\}`,
    );
    const m = rustSrc.match(re);
    if (!m) fail(`Missing spec() arm for BuiltinAcpAgent::${variant}`);
    const idM = m[1].match(/\bid:\s*"([^"]+)"/);
    const iconM = m[1].match(/\bicon_key:\s*"([^"]+)"/);
    if (!idM || !iconM) fail(`spec() arm for ${variant} missing id or icon_key`);
    rustSpecs.set(idM[1], { variant, id: idM[1], iconKey: iconM[1] });
}

const jsPath = path.join(ROOT, 'web/src/js/acp_agents.js');
const { BUILTIN_ACP_AGENTS, FALLBACK_AGENT_SVG_PATHS } = await import(pathToFileURL(jsPath).href);

const jsIds = Object.keys(BUILTIN_ACP_AGENTS).sort();
const rustIds = [...rustSpecs.keys()].sort();
if (JSON.stringify(jsIds) !== JSON.stringify(rustIds)) {
    fail(`Agent ID mismatch: Rust=[${rustIds.join(', ')}] vs Web=[${jsIds.join(', ')}]`);
}

const fallbackSig = JSON.stringify(FALLBACK_AGENT_SVG_PATHS);
const seenSvgs = new Map();
for (const [id, rSpec] of rustSpecs.entries()) {
    const wSpec = BUILTIN_ACP_AGENTS[id];
    if (!wSpec) fail(`Missing web agent registry entry for '${id}'`);
    if (wSpec.iconKey !== rSpec.iconKey) {
        fail(`iconKey mismatch for '${id}': Rust='${rSpec.iconKey}' vs Web='${wSpec.iconKey}'`);
    }
    if (!Array.isArray(wSpec.svgPaths) || wSpec.svgPaths.length === 0) {
        fail(`Web agent '${id}' must define non-empty svgPaths`);
    }
    const sig = JSON.stringify(wSpec.svgPaths);
    if (sig === fallbackSig) {
        fail(`Web agent '${id}' must not reuse FALLBACK_AGENT_SVG_PATHS`);
    }
    if (seenSvgs.has(sig)) {
        fail(`Web agent '${id}' duplicates icon SVG of '${seenSvgs.get(sig)}'`);
    }
    seenSvgs.set(sig, id);
}

console.log(`check-agent-contract: OK (${rustIds.length} built-in agents: ${rustIds.join(', ')})`);
