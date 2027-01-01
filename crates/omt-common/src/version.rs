/// Version of the bundled and signed OTA omta application bundle.
/// Bump when `web/static` runtime content changes.
pub const WEB_ASSETS: &str = "5.14.2"; // 5.14.2: Separate offline and partially unreachable devices in sidebar sync banner, clamp approval tray and fold long permission blocks with expand/collapse, improve Files video player zoom-out/landscape/video-only rotation, remember downloaded files with open-or-redownload prompt, render signed bilingual update changelogs, and auto-resize New Session initial prompt up to 10 lines with streamlined handoff copy. 5.14.1: Add Handoff to Agent submenu workflow with instant dialog open and live loading progress, Send to device quick-send menu for selected text and links with persistent background Peer connections, live 3-step sidebar and preview sync progress with incremental per-device updates, fix cold-start cached session restore when local page sessions exist, remove Android HTML5 drag ghost on page long-press, return to file list on back from preview with per-session file state cache, quick-edit icon on custom providers, Split View stop button fix, and modernized session wording. 5.14.0: Add in-process omt-media:// streaming video/audio preview with fullscreen player, draggable scrubber, and long-press 2x boost, async streaming file downloads with raw desktop IPC, 800ms throttled speed display, and in-place download bar updates, serialized Page Session bounds sync, targeted multi-window handoff, and scene-gated YOLO toggle, Split View smart empty row/column shrink, unified searchable combobox and CLI agent command selector, OpenCode and OpenCode Go provider templates, split open-link and multi-link copy submenu, and UI theme CI guard. 5.13.2: Add in-place Page Session webview rebuild with backdrop freeze and auto-retry, legacy Claude/Codex/Pi ACP adapter upgrade and in-place session restart UX, unified npm mirror picker with custom registry URL, Add model provider shortcut, theme-aligned status/reconnect/permission banners, 3-mode Tailscale/DERP setup guide, and ACP paged history retry recovery. 5.13.1: Guard Direct install commands when identity pubkey is unavailable. 5.13.0: Add dedicated Pages sidebar tab and unified Page Session docking/control bar with cross-window events, Osan progressive tool/knowledge loading (14 core tools + tool_load/osan_runbook) with compressed page_* tools and remote session_file upload/delete, LaTeX MathML rendering, resumable file downloads with speed display, ACP/mobile font scaling, dual 5h/weekly quota rings, dimmed send-until-ACK UX, compact narrow-screen pills, and Split View status/overlay fixes. 5.12.1: Move Osan Schedules to sidebar Chats/Schedules tabs with grouped run history, add in-session cron_create/list/delete and complexity-aware watch_subscribe watchdogs, render structured event cards, upgrade pinned /goal bar to ACP parity with live activation, expose full ACP queue/control ops, add inline Info rename and 3-way run limit toggles with help tooltip, balance 2-row scope picker, fix Info Session ID copy, enable Osan settings in mobile/store builds (opt-in off), and fix ACP inline login idle/iPad Enter/scroll jump. 5.12.0: Add ACP Side Terminal with full terminal parity and instant async close, mobile Temporary Local Shell with Quick SSH history and Soft Keyboard v3 reuse, auto-fastest update mirror with badge notifications, background Peers popups, fork-based edit last message, unified context-menu icons, draft attachment caching, and jump-to-bottom spacing fixes. 5.11.4: Honor iOS safe areas across Debug Console, modals, and standalone pages, fix iOS Chinese IME composer occlusion and narrow-screen New Session layout, allow deleting offline direct devices, and sync iOS native status bar and window theme. 5.11.3: Fold consecutive ACP background task results, detect links and files in ACP and terminal right-click or long-press menus, fold auto-retry attempts, guide inline sign-in and one-click macOS Claude Keychain cleanup on OAuth expiry, add developer target-version omtn downloads with older-mirror badges, and group the Files preview toolbar for narrow panes. 5.11.2: Fold consecutive auto-approved ACP permissions, split subagents and background tasks into two tabs with main-aligned subagent details, unify the ACP status pill across agents, clear macOS traffic lights in Settings and Help, clarify pending mirror selection, and fix Android ACP attach and mobile landscape UX. 5.11.1: Support Claude banked resets with cached usage, manual refresh and CLI terminal launch, self-heal stalled ACP and device mux sync, and fix dark-theme contrast, mobile input capitalization, plain-text toasts, keyboard reconnect access, Security tab i18n and sign-in renewal retries. 5.11.0: Restore interrupted agent sign-in prompts and show per-device relay guidance during reconnects. 5.10.9: Edit direct settings, show inline agent installation progress and retry authorization key loading. 5.10.8: Show Claude model versions and keep the Send label stable when starting a conversation. 5.10.7: Inspect running tools and subagents, recover sign-in after reconnect and retry Claude after signing in on the device. 5.10.6: Start a new conversation with + next to History and resume the previous one before sending a message. 5.10.5: Start a blank session with + next to History, compact narrow pane headers and show provider switch progress. 5.10.4: Keep popups open during scrolling, render side answers and ask before interrupting an agent. 5.10.3: Organize device agent settings and sign-in, add per-agent proxy preferences, and improve Files with Markdown preview and rich text copying. 5.10.2: Open bracketed Markdown links, switch individual messages between source and preview, and offer a Pi upgrade. 5.10.1: Reconnect silent device links, restore cached sessions, preserve scroll position and use supported speed settings. 5.10.0: Keep the current message in view when entering or leaving reading mode. 5.9.4: Locate devices, manage upgrades, fork conversations and ask side questions. 5.9.3: Assembled web asset refresh for 5.9.3. 5.9.2: Simplify nearby device pairing and transfers without an account selector. Preserve local transfer history. 5.9.1: Recover split layouts, clarify Codex provider changes and compact offline session status. 5.9.0: Keep local drafts, show cached sessions offline and improve history and compact layouts. 5.8.30: Retain history gap notices after a failed write and honor the bundled script policy in the debug console. 5.8.29: Persist local ACP drafts and last known status and open paginated tool details on the latest page. 5.8.28: Speed up session restore and adapt goals and ACP controls to split pane width. 5.8.27: Preview cached devices, sessions and ACP history before reconnecting, with read-only controls and last sync times. 5.8.26: Keep primary session windows open when a multi-profile workspace loses connectivity during refresh. 5.8.25: Keep Files dialogs in their own window, support agent ordering and stabilize compact session controls during streaming. 5.8.24: Add transcript reading mode, compact session details and tasks, and keep minimized session controls visible. 5.8.23: Show Antigravity executor failures once and mark failed execution groups in live and restored conversations. 5.8.22: Keep the model menu inside the session window and restore the selected session when opening a new window. 5.8.21: Return previews to the containing folder, insert file paths into ACP drafts, browse Windows drives and show agent insertion status. 5.8.20: Add developer update controls and two-level Osan management, simplify terminal copying and show agent tasks. 5.8.19: Choose sign-in methods in ACP sessions, keep menus open during split-pane output and show download cards for unsupported files. 5.8.18: Clarify session type selection, streamline device authorization and distinguish provider context usage from native Antigravity metrics. 5.8.17: Guide direct device setup and key authorization. Keep the provider and routed model in sync and suppress false success messages after a provider switch fails. 5.8.16: Agent-first session creation, device grouping and authorization, directory suggestions, user-local npm bootstrap and compact install controls. 5.8.15: Prompt for P-384 and Ed25519 public-key authorization on direct devices, retry after authorization, and keep per-node TLS pins out of TXT discovery. 5.8.14: Add npx timeout global/mirror installer and broken-cache repair actions, Qoder/agent login guidance with one-click terminal login, restore rejected prompts back into the composer, polish new-session device cards and editable directory browser with inline mkdir, and raise short ACP bubble min-width. 5.8.13: Fix O(N^2) IndexedDB eviction freeze when ACP sessions reach the 8 MiB cache cap, switch cache load to readonly, and cap IndexedDB waits to 150ms so local storage never blocks live session sync. 5.8.12: Route Android APK and iOS IPA downloads to the official release-omtn channel and mirrors. 5.8.11: Prevent ACP sessions from mounting as raw xterm.js on catalog race and auto-reconcile misclassified entries to AcpSessionView, add Codex Fast mode toggle and /fast command, and complete local settings backup export coverage using native file save. 5.8.10: Qoder custom LLM provider UI, user-edited initial session name sync, Android IME upward swipe dead-gap fix, mutating catalog busy retry (#24), GFM Markdown table rendering fix, async device info refresh on tooltip/modal, takeover live-mux online retention, sidebar touch tab swipe, and exited ACP session recovery bar. 5.8.9: Allow selecting uninstalled ACP agents with guided terminal installation, live progress bar/cancel/custom npm mirror picker, silent auto history backfill from Agent, and clearer clock-history header icon. 5.8.8: Deduplicate Antigravity plain-text ask_question echo behind the interactive question wizard, preserve duration metadata, and fix question card footer timestamp padding. 5.8.7: Add one-click Reload history from Agent button beside the retained history start notice for legacy truncated ACP sessions. 5.8.6: Remove peer-transfer paywall checks, jump-to-bottom unread badge & scroll-lock, replay timestamps, all-agent auto-retry & edit-last UI, queue insert-all, @ file mention, Codex / skills, paginated fold/tool details, CJK URL & mid-sentence trigger fixes, and settings UX. 5.8.5: Align New ACP Session labels, improve LLM provider error/upgrade hints, searchable template dropdown, per-provider model filtering, thinking-level multi-select, K-token unit toggle, and sticky Save with unsaved exit confirmation. 5.8.4: Model popover full-height display, quota concrete reset clock & banked resets, dual rich/plain copy buttons, Android bottom toolbar scroll-clamp fix, device Agent dropdowns & visual LLM provider manager with test/migration, Files breadcrumb whole-segment collapse/wrap and fullscreen image preview. 5.8.3: ACP subscription quota ring/popover, compact create-session modal & recent CWD button, per-device Agent defaults, inline omtc upgrade & omts version display, menu non-selectable text, user bubble width & image preview back handling. 5.8.2: ACP 嵌套列表渲染修复、图片预览右键另存为与复制、发送后图片缩略图、粘贴附件发送时上传进度栏、设备级 Agent 空闲/内存策略与单会话常驻开关、sandbox:/ 链接与选区探测、历史会话自动选中与目录选择器优化. 5.8.1: ACP history cache compression, Osan 5-issue fixes, store update checks, official agent logos, Qoder icon, queued prompt edit recall, single-question ask_question UI. 5.8.0: v5.8.0 ACP semantic goal markers, model/thinking submenus, unified mode menu, copy tooltips, i18n audit, Files breadcrumb ellipsis & multi-select. 5.7.0: ACP resume/fork, CWD switch, /goal block, folding, previews, Enter mode, Osan fixes.
pub const PROTOCOL: &str = "3.32.0";
/// First PROTOCOL carrying the P2P data-plane signaling types. omts gates
/// grant evaluation (and SIGNAL forwarding) on the device advertising at least
/// this version, so an older omtc never sees a frame it cannot decode.
pub const P2P_DATA_PLANE_PROTOCOL: &str = "3.29.0";
pub const CLIENT: &str = "5.14.2"; // 5.14.2: Keep macOS transport and holder under LaunchAgent (AbandonProcessGroup) across upgrades, takeovers, and restarts to prevent Keychain prompts, fix Codex third-party to OpenAI compact 400 and rollout sanitization, send Authorization Bearer in Anthropic provider tests, and raise FileOperationQueue capacity to 64. 5.14.1: Support Codex >272k/1M model-catalog.json and context flags with max_output_tokens, rewrite unsupported rollout model slugs, tolerate historical Codex items when forking onto Anthropic providers and multi-turn Guardian Review, link zero-copy forked session parent history, fix Pi unprompted provider switch, and add acp_handoff_info catalog RPC for native Agent Session ID and session file lookup. 5.14.0: Support chunked media streaming reads for omt-media:// Range preview, add optional sliding-window download backpressure via acked_bytes, select the newest ACP adapter across PATH including custom legacy adapters, log native Claude rename in history, acknowledge /goal submits on goal_update, and support developer-mode custom mirror/version upgrades. 5.13.2: Migrate Claude ACP adapter to @agentclientprotocol/claude-agent-acp (effort/fast/ultracode, native quota/status, rewind/async tasks/subagents, one-time thought_level migration), adopt codex-acp 2.18.0 and openma-pi-acp, add in-place restart_adapter with installed_ready detection, preserve paged history across resubscribe while summarizing historical available_commands, support custom npm registry URLs with rich install logs, and add 3-mode Tailscale/DERP switching (HOLDER 2.1.22). 5.13.0: Add resumable chunked file download offsets, track Codex autonomous goal turns via threadStatus, support live Claude Code thinking depth (thought_level), polish Qoder in-session device auth, improve TCP P2P bulk transfer stability, and surface structured JSON-RPC ACP error details. 5.12.1: Disable ACP clientCapabilities.fs overrides so Claude and Pi keep native multimodal Read/Write/Edit tools, add sessionless omtc device exec with detailed help and --json across device subcommands, fix ACP login/Keychain error states and OSStatus logging, and forward OMT_CLIENT_VERSION on remote macOS builds. 5.12.0: Add omtc device remote CLI with TOFU import, ACP Side Terminal with multi-window sync and child-process close guard, fork-based edit last message for Claude and Antigravity, inline macOS Keychain unlock, subagent history streaming, quota no-retry, Happy Eyeballs dial, and compile-time version overrides. 5.11.3: Trigger guided inline login on OAuth expiry without auto-retrying, allow manual inline login from idle or sleeping ACP sessions, and detect and clear stale macOS Claude Keychain entries shadowing .credentials.json. 5.11.2: Allow ACP permissions during background subagents and autonomous continuation turns, and include structured tool input, status, and output in subagent history details. 5.11.1: Read Claude quota and banked resets from local cache with manual PTY refresh, remove Codex direct wham/usage fallback, and reset DERP listener backoff after healthy sessions. 5.11.0: Find the Pi SDK using the session directory and agent PATH during sign-in. 5.10.9: Prefer healthy DERP servers and avoid restarting the transport after an idle holder exits. 5.10.8: Use the installed Claude Code for first-party sessions and stop retrying unavailable models. 5.10.7: Support task inspection and private sign-in recovery. Detect Antigravity CLI separately from the editor. 5.10.6: Start a fresh agent conversation in the same OMT session and support quick resume. 5.10.5: Reuse compatible Qoder providers without restarting and preserve first-session history. 5.10.4: Resolve the Pi SDK, improve Claude side questions and guard interruption of queued prompts. 5.10.3: Use device proxy preferences for agents, manage installations on-device and support provider changes before the first Qoder prompt. 5.10.2: Diagnose incompatible Pi versions during ACP startup. 5.10.1: Restore stalled device output and deliver terminal snapshots in order. Use built-in provider management. 5.10.0: Public source and reproducible build instructions for the terminal and agent client. 5.9.4: Keep background tasks active and support device upgrades and Claude side questions. 5.9.3: Client train alignment for 5.9.3. 5.9.2: Align the device client with the 5.9.2 release. No change to remote terminal or file transfer protocols. 5.9.1: Separate Claude background results from user turns and suspend terminal flush polling while idle. 5.9.0: Improve holder handoff, session recovery and cross-platform reliability. 5.8.23: Preserve holder ownership during upgrades and apply transport deadlines consistently across platforms. 5.8.22: Keep the Claude window usable when the requested history is missing. 5.8.21: Keep terminal and ACP sessions running across compatible transport upgrades with a shared omtc-holder. Initial migration requires one manual restart. 5.8.20: Translate Codex requests to Anthropic Messages when Responses explicitly rejects unsupported tools. 5.8.19: Allow provider switching before the first Claude Code prompt and report structured Gemini bridge failures in Antigravity. 5.8.18: Report Gemini bridge context limits and tool history errors, restore tool results correctly and fix Windows ACP paths and npm repair. 5.8.17: Handle live agent steering and concurrent replies, load Qoder provider profiles and fix Windows npm launch and executable replacement. 5.8.16: Allow signed upgrades to exact versions, improve Pi and OpenCode login, and manage agent skills and MCP settings. 5.8.15: Support in-session sign-in for six ACP agents, apply provider context limits and recover transient failures. 5.8.14: Route Antigravity through OpenAI and Anthropic providers, confirm model selection before switching providers and let Claude flush before resume. 5.8.13: Start direct devices automatically, print connection settings after startup and check public keys with OpenSSH in the shell installer. 5.8.12: Bypass npx auto-upgrade stalls via direct launch of verified cached adapters, add on-demand npx adapter diagnosis/repair and startup auth/timeout classification, echo client_req_id on edit_last_message rejections, and add create_dir catalog RPC. 5.8.11: Ship omtc catalog & binaries for the v5.8.10 full omtn train (bundling WEB_ASSETS 5.8.13 IndexedDB eviction fix and production-signed Android APK & iOS IPA). 5.8.10: Re-publish omtc catalog and binaries for the v5.8.9 full omtn train (adding production-signed Android APK and iOS IPA entries to metainfo.json). 5.8.9: Clear stale startup/turn state when loading historical ACP sessions so queued prompts dispatch cleanly, emit clear turn_error when idle prompt dispatch is blocked, and preserve Codex fast-mode across idle sleep wake. 5.8.8: Qoder custom LLM provider support, user-edited initial ACP session name sync, ACP session-list inflight cancellation fix and Core/Aux catalog slot split (#24), takeover relay eviction backoff and reconnect wake, and in-place revival/fork of exited ACP sessions. 5.8.7: Support silent Agent history backfill (omit system_notice and no-op on empty replay) and always expose OpenCode in agent discovery even when uninstalled. 5.8.6: Retain full ACP session history in per-session disk archive (100k events / 128 MiB) across RAM eviction and omtc restarts, serve history_page/history_detail seamlessly from RAM+disk, and preserve existing history if same-session Agent reload returns empty replay. 5.8.5: All-agent configurable auto-retry, P2P download pacing, native Claude rename & OMT name pin, Codex banked resets & rewind edit, queue insert-all, and historical replay timestamp recovery. 5.8.4: Stop Antigravity ACP from sending bogus /rename prompt turns when RPC rename is unsupported. 5.8.3: Visual LLM provider CRUD/test/export/import with multi-model metadata & Claude [1m] suffix, omtc agent CLI subcommand, omtc-persisted device Agent settings, and Antigravity banked resets parsing. 5.8.2: ACP subscription quota probing, historical session list caching, model_id selection, ghost exited session fix, remote UpgradeOmtc catalog op, and omtc restart SIGHUP/EIO survival inside OMT PTY. 5.8.1: ACP 空闲休眠与系统内存预算策略、单会话常驻开关、Qoder CLI 支持、opencode 会话头自动注入、ACP 重命名同步、历史会话标题 UTF-8 截断修复. 5.8.0: v5.8.0 built-in ACP agent contract, GOAL_COMPLETE/CANCELLED detection with goal_rev guard, safe file_copy and no-clobber file_move. 5.7.0: ACP resume/fork, CWD switch, /goal, Codex guarded, OpenCode/Pi/Responses fixes, crontab flock.
/// Effective client version reported by compiled `omtc` binaries.
/// Defaults to [`CLIENT`], and can be overridden at compile time via
/// `OMT_CLIENT_VERSION` (e.g. `5.11.4-beta.1`) for beta/local test builds
/// without mutating the release literal parsed by packaging scripts.
pub const CLIENT_BUILD: &str = match option_env!("OMT_CLIENT_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => CLIENT,
};

pub const PROJECT: &str = "5.14.2"; // 5.14.2: Keep macOS omtc under LaunchAgent across upgrades and restarts, fix Android streaming video >2 GiB reads and .mov playback, persist downloaded file handles with open/exists checks, support bilingual signed changelogs and same-line prerelease switching, enforce canonical 0.dev dev APK SemVer, and bundle WEB_ASSETS 5.14.2 and CLIENT 5.14.2. 5.14.1: Fix Android omt-media:// Range streaming video playback, enforce dev APK semver with date and commit hash, restore legacy omtd update path compatibility, and bundle WEB_ASSETS 5.14.1 and CLIENT 5.14.1. 5.14.0: In-process omt-media:// Range streaming media preview and full-screen video player, async streaming file downloads with zero-Base64 desktop binary IPC, persistent staging handles, same-FS rename commit, and optional sliding-window backpressure, macOS Page Session atomic multi-display frame/attach resync, in-place webview rebuild, and multi-window ownership, Claude/Codex/Pi ACP adapter upgrades, and Split View smart empty track shrink. 5.13.1: Fix fresh-install desktop identity lookup and Direct install pubkey guard. 5.13.0: Embedded Page Sessions across desktop/mobile with native docking, backdrop snapshots, Gemini Task bridge, and 8 MiB/Brotli omta updater; Osan progressive on-demand tool/knowledge loading, remote file upload/delete, and session authorization; LaTeX math rendering, resumable file downloads, ACP font scaling, dual quota rings, Claude thinking depth, and Codex autonomous turn tracking. 5.12.0: Add built-in mobile Temporary Local Shell with pure-Rust SSH and persistent known_hosts, automatic mirror speed detection, background Peers availability, Side Terminal for ACP sessions, omtc device remote CLI, and MITNC-1.1 license. 5.11.1: Accept pre-release SemVer in omta_ready without polluting highest_seen_version, report compile-time omtn versions with target-version verified downloads, restore macOS multi-monitor window frames atomically without resurrecting closed main windows, and require double Cmd+Q to quit on macOS. 5.11.0: Edit direct connections in native apps and support selective relay on punch-only servers. 5.10.0: First release from the public repository. Build the server and native apps from one checkout. 5.9.3: Release desktop window restore and mobile fixes. 5.9.2: Use local network discovery and direct pairing for Peers without account services. Retain server support for earlier clients. 5.9.0: Improve relay ownership, desktop window connection sharing and mobile background power use. 5.8.16: Isolate relay state, keep proxy credentials scoped to their endpoint and restore mobile sign-in after browser authorization. 5.8.15: Share desktop device connections across windows and bundle web 5.8.28. 5.8.14: Support targeted signed omta updates and bundle the redesigned Osan and connection key settings. 5.8.13: Bundle WEB_ASSETS 5.8.17 with guided device setup, compact authorization and consistent provider selection. 5.8.12: Build CLIENT 5.8.13 with the updated direct installers and WEB_ASSETS 5.8.15 with public-key authorization prompts. 5.8.11: Ship CLIENT 5.8.12 (direct cached npx adapter launch, on-demand npx repair, startup auth/timeout diagnostics, create_dir RPC) and WEB_ASSETS 5.8.14 (adapter recovery/login UX, rejected prompt restore, new-session device card & directory browser polish, short bubble min-width). 5.8.10: Full omtn release train bundling WEB_ASSETS 5.8.13 (IndexedDB O(N^2) eviction freeze fix & 150ms cache-sync cap) with production-signed Android APK and iOS IPA alongside Windows/macOS/Linux desktop bundles. 5.8.9: Full omtn release train including production-signed Android APK and iOS IPA alongside Windows/macOS/Linux desktop bundles, and WEB_ASSETS 5.8.12. 5.8.8: ships CLIENT 5.8.9 (unblock loaded ACP session prompt queue and restore Codex Fast mode across idle sleep) and WEB_ASSETS 5.8.11 (prevent ACP sessions from mounting as raw xterm with auto-reconciliation, Codex Fast mode UI, and complete local settings backup export). 5.8.7: v5.8.7: omts relay eviction close frame (4001) preventing takeover offline races; ships CLIENT 5.8.8 and WEB_ASSETS 5.8.10. 5.8.6: v5.8.6: ships CLIENT 5.8.7 (silent Agent history backfill and discoverable uninstalled OpenCode) and WEB_ASSETS 5.8.9 (uninstalled Agent guided terminal installer with live progress/cancel/custom mirror picker, silent Agent history backfill, and clock history icon). 5.8.5: v5.8.5: ships CLIENT 5.8.6 (full per-session ACP disk history archive across RAM eviction and omtc restarts) and WEB_ASSETS 5.8.7 (one-click Reload history from Agent fallback). 5.8.4: v5.8.4: ships CLIENT 5.8.5 and WEB_ASSETS 5.8.6 with zero paywall restrictions across all platforms, ACP auto-retry, P2P download pacing, replay timestamps, and scroll-locked unread badge. 5.8.3: v5.8.3: ships CLIENT 5.8.4 (avoid bogus Antigravity ACP /rename prompt turns) and WEB_ASSETS 5.8.5 (aligned New ACP Session labels, LLM provider UX polish, per-provider model filtering, thinking multi-select, K-token unit toggle, sticky Save & unsaved exit guard). 5.8.2: v5.8.2: ships CLIENT 5.8.3 (visual LLM provider CRUD/test/migration, omtc agent CLI, omtc-persisted device Agent settings, banked resets) and WEB_ASSETS 5.8.4. 5.8.1: omts live client_version overlay & relay persistence; omtn workspace /api/v1/version allowlist; ships CLIENT 5.8.2 and WEB_ASSETS 5.8.3. 5.8.0: v5.8.0 ACP UX polish, built-in agent icons & contract, Files multi-select & breadcrumb ellipsis, desktop Osan window, mobile bottom toolbar default. 5.7.0: v5.7.0 ACP workflow & UX overhaul, Osan native probes, WS doc-gen guards.
/// omta ↔ omtn host-command compatibility contract.
/// Bump when omta requires a native command or behavior older omtn builds lack
/// (hard dependency — NOT for capabilities omta uses with a fallback). mobile
/// `open_external_url` is detected at runtime via try/catch invoke and has a
/// window.open fallback, so it must NOT raise this contract: bumping it blocks
/// older omtn from OTA-ing an omta whose other changes don't need the contract.
/// `clipboard_write_text` follows the same rule (web clipboard first, native
/// command as a detected fallback for the Android WebView).
pub const OMTN_CONTRACT: u32 = 7;
/// Holder runtime contract version (omtc ↔ long-lived pty-holder process).
/// Bump when holder IPC changes OR holder behavior changes require restarting
/// an already-running holder to get the new semantics.
///
/// A bump does not restart running holders by itself (issue #16, owner's
/// call: sessions must survive an upgrade): [`HOLDER_COMPATIBLE_SINCE`] says
/// how far back the clients of this build still work with an older holder,
/// and the transport can request retirement once all work has drained.
pub const HOLDER: &str = "2.1.25"; // 2.1.25: Emit standard reasoning summary_text for Codex bridge replies, sanitize legacy Codex rollout reasoning items on OpenAI resume/fork, and expand FileOperationQueue concurrency to 64. 2.1.24: Respect model max_output_tokens and Codex >272k/1M model-catalog.json, tolerate historical Codex rollout items on Anthropic fork, link zero-copy fork_parent history, fix Pi unprompted provider switch, and expose acp_handoff_info catalog lookup. 2.1.23: Select newest ACP adapter across PATH with custom legacy detection, emit native rename history entries, acknowledge /goal submits on goal_update, and support chunked media streaming reads. 2.1.22: Support in-place ACP adapter restart (restart_adapter) with installed_ready detection, preserve paged history channels across resubscribe/snapshot, and summarize historical available_commands events. 2.1.21: Migrate Claude ACP adapter to @agentclientprotocol/claude-agent-acp (effort/fast/ultracode, native quota/status, cursors, AIR rewind/async tasks/subagents, one-time thought_level migration), upgrade Codex 2.18.0 integration, and detect legacy Claude/Codex/Pi adapters on attach. 2.1.20: Track Codex autonomous goal turns via threadStatus, support live Claude Code thinking depth (thought_level), add resumable chunked file downloads, and refine Qoder in-session login and ACP error diagnostics. 2.1.19: Disable ACP clientCapabilities.fs overrides for native multimodal Read/Write/Edit and fix ACP login/Keychain error state transitions. 2.1.18: Add ACP Side Terminal companion PTY with VT100 snapshot replay and child-process close guard, fork-based edit last message for Claude and Antigravity, inline macOS Keychain unlock, streaming subagent history, and quota no-retry. 2.1.17: Support idle and sleeping manual ACP inline login, OAuth expiry login guidance without auto-retry, and one-click stale macOS Claude Keychain cleanup. 2.1.16: Allow ACP permissions during background subagents and autonomous continuation turns, and enrich subagent history details with tool input, status, and output. 2.1.15: Use local cache and manual PTY refresh for Claude quota and banked resets, and remove Codex direct HTTP quota fallback. 2.1.14: Resolve the Pi SDK for inline sign-in using the agent environment. 2.1.13: Report the foreground Claude response model separately from the selection alias. 2.1.12: Track agent tasks and keep a private login flow available across reconnects. 2.1.11: Keep the OMT session, working directory and provider when starting a new agent conversation. Remember the previous conversation for quick resume. 2.1.10: Report provider switches and keep compatible Qoder sessions running. 2.1.9: Support scoped queue interruption, Pi startup and Claude side questions. 2.1.8: Apply agent network preferences and preserve existing Qoder conversations during provider changes. 2.1.7: Report incompatible Pi versions during agent startup and resume. 2.1.6: Preserve terminal snapshots under queue pressure.

/// ACP ownership changed in 2.1.0. The older PTY protocol must remain
/// readable for diagnostics and explicit migration, not for takeover.
pub fn holder_hosts_acp(version: &str) -> bool {
    matches!(version_tuple(version.trim()), Some((2, 1.., _)))
}
/// Oldest holder runtime contract whose sessions the clients of THIS build
/// can still use as they are (issue #16, old-holder compatibility). Holders
/// from here up to — not including — [`HOLDER`] predate the token-proof
/// round of 1.10.0: they cannot prove anything, so this build's clients
/// greet them the way their own contemporaries did (token first), and only
/// once the installation's records and the holder's identity have been
/// verified (`omtc::runtime::holder_trust`). Older ones, or one that
/// recorded no version, are not talked to: they have to be restarted.
///
/// Raise it together with a HOLDER bump whose new clients genuinely need
/// the new holder; never lower it.
pub const HOLDER_COMPATIBLE_SINCE: &str = "1.9.11";

/// The first holder that proves it holds the IPC token before a client
/// sends it (the token-proof round of 1.10.0). Kept apart from
/// [`HOLDER`] on purpose (issue #16, owner's decision): when HOLDER is
/// raised, a holder of this line or later stays a holder that PROVES — it
/// is never greeted the old, token-first way, which is for
/// [`HOLDER_COMPATIBLE_SINCE`] up to here. Raise it only when the proof
/// protocol changes in a way old provers cannot follow; never lower it.
pub const HOLDER_PROOF_SINCE: &str = "1.10.0";

/// Where the version a running pty-holder recorded (`pty-holder.version`,
/// written by `omtc pty-holder` at startup) stands relative to THIS build:
/// what its clients may assume about that holder, and what `omtc upgrade`
/// does about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolderVersionClass {
    /// At or above this build's [`HOLDER`]: it proves it holds the IPC
    /// token before a client sends it.
    Current,
    /// Older than [`HOLDER`], at or above [`HOLDER_PROOF_SINCE`]: an
    /// earlier build of the proving line. It proves, like this one.
    Proves,
    /// At or above [`HOLDER_COMPATIBLE_SINCE`] and below
    /// [`HOLDER_PROOF_SINCE`]: a holder of the token-first line. It cannot
    /// prove anything (it predates the proof round) and is greeted the old,
    /// token-first way — but only once its record and its identity are
    /// verified.
    Legacy,
    /// Older than [`HOLDER_COMPATIBLE_SINCE`]: this build does not know how
    /// to talk to it. Nothing is sent to it; it has to be restarted.
    TooOld,
    /// No version at all, or not `X.Y.Z`: the record vouches for nothing.
    /// Whether the holder can prove its identity is not known beforehand —
    /// the client asks, and a holder that cannot answer is not talked to.
    Unknown,
}

/// Classify the version a running holder recorded. Anything that is not
/// `X.Y.Z` reads as [`HolderVersionClass::Unknown`]: a record that cannot
/// be understood vouches for nothing.
pub fn holder_version_class(recorded: &str) -> HolderVersionClass {
    // The bounds parse — `const _: () = assert!(..)` below saw to it.
    holder_version_class_in(
        recorded,
        HOLDER,
        HOLDER_PROOF_SINCE,
        HOLDER_COMPATIBLE_SINCE,
    )
    .unwrap_or(HolderVersionClass::Unknown)
}

/// [`holder_version_class`] against an explicit range: `current` is the
/// build's HOLDER, `proof_since` and `compatible_since` its
/// [`HOLDER_PROOF_SINCE`] and [`HOLDER_COMPATIBLE_SINCE`]. `Err(())` when
/// the recorded version is not `X.Y.Z`; a bound that is not `X.Y.Z` makes
/// the answer `Err(())` too (it cannot happen — the constants are checked
/// at compile time).
fn holder_version_class_in(
    recorded: &str,
    current: &str,
    proof_since: &str,
    compatible_since: &str,
) -> Result<HolderVersionClass, ()> {
    let version = version_tuple(recorded.trim()).ok_or(())?;
    let current = version_tuple(current).ok_or(())?;
    let proof_since = version_tuple(proof_since).ok_or(())?;
    let compatible_since = version_tuple(compatible_since).ok_or(())?;
    if !newer(Some(current), Some(version)) {
        Ok(HolderVersionClass::Current)
    } else if !newer(Some(proof_since), Some(version)) {
        Ok(HolderVersionClass::Proves)
    } else if !newer(Some(compatible_since), Some(version)) {
        Ok(HolderVersionClass::Legacy)
    } else {
        Ok(HolderVersionClass::TooOld)
    }
}

#[test]
fn retirement_requires_cooperation_and_a_forward_compatible_target() {
    assert!(can_retire_holder("2.1.5", "2.1.6"));
    for (old, target) in [("2.1.4","2.1.6"), ("2.1.5","2.1.5"), ("2.1.6","2.1.5"),
                          ("2.1.5","3.0.0"), ("2.1.5",""), ("unknown","2.1.6")] {
        assert!(!can_retire_holder(old, target));
    }
}

pub fn holder_can_hibernate_for_upgrade(running: &str) -> bool {
    version_tuple(running).is_some_and(|v| v >= (2, 1, 9))
}

pub fn can_retire_holder(running: &str, target: &str) -> bool {
    matches!((version_tuple(running), version_tuple(target)),
        (Some(old), Some(new)) if old >= (2, 1, 5) && old < new && new.0 == old.0)
}

/// `X.Y.Z` — nothing else; the holder writes exactly [`HOLDER`].
const fn version_tuple(version: &str) -> Option<(u64, u64, u64)> {
    let bytes = version.as_bytes();
    let mut parts = [0u64; 3];
    let mut part = 0;
    let mut digits = 0;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'.' {
            if digits == 0 || part == 2 {
                return None;
            }
            part += 1;
            digits = 0;
        } else if byte.is_ascii_digit() {
            let value = match parts[part].checked_mul(10) {
                Some(value) => match value.checked_add((byte - b'0') as u64) {
                    Some(value) => value,
                    None => return None,
                },
                None => return None,
            };
            parts[part] = value;
            digits += 1;
        } else {
            return None;
        }
        i += 1;
    }
    // All three segments reached, the last one not empty: `1.10` and `2`
    // are not versions a holder ever wrote (issue #16, codex round 6 —
    // read as `1.10.0` and `2.0.0` they passed for current).
    if digits == 0 || part != 2 {
        return None;
    }
    Some((parts[0], parts[1], parts[2]))
}

/// Lexicographic "a is newer than b"; `None` is newer than nothing.
const fn newer(a: Option<(u64, u64, u64)>, b: Option<(u64, u64, u64)>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.0 > b.0 || (a.0 == b.0 && (a.1 > b.1 || (a.1 == b.1 && a.2 > b.2)))
        }
        _ => false,
    }
}

/// The bounds the three holder-line constants must keep (pure, so a test
/// can pin the RULE, not just today's values): all three parse, the proof
/// line is at or above the compatibility floor — the Legacy band may be
/// EMPTY, floor = proof is by design — and at or below this build's
/// HOLDER. The compile-time assert below and the test share this one rule
/// (issue #16, codex round 7, small item: the assert required floor < proof
/// while the words said floor <= proof).
const fn holder_bounds_are_valid(
    holder: Option<(u64, u64, u64)>,
    proof_since: Option<(u64, u64, u64)>,
    compatible_since: Option<(u64, u64, u64)>,
) -> bool {
    matches!((holder, proof_since, compatible_since), (Some(_), Some(_), Some(_)))
        && !newer(compatible_since, proof_since)
        && !newer(proof_since, holder)
}

const _: () = assert!(
    holder_bounds_are_valid(
        version_tuple(HOLDER),
        version_tuple(HOLDER_PROOF_SINCE),
        version_tuple(HOLDER_COMPATIBLE_SINCE)
    ),
    "HOLDER, HOLDER_PROOF_SINCE and HOLDER_COMPATIBLE_SINCE must be X.Y.Z, ordered: \
     HOLDER_COMPATIBLE_SINCE <= HOLDER_PROOF_SINCE <= HOLDER (the Legacy band may be \
     empty: the floor may sit exactly at the proving line)"
);

/// Launcher ↔ worker handshake contract.
/// Bump ONLY when the env var name, slot path, or `OMT_LAUNCHED_BY` protocol changes.
pub const LAUNCHER_CONTRACT: &str = "1.0.0";

// Compile-time sanity (was a runtime test assert): the contract counter is
// monotonic and must never regress to zero.
const _: () = assert!(OMTN_CONTRACT > 0, "OMTN contract must be non-zero");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_constants_not_empty() {
        assert!(!PROTOCOL.is_empty(), "PROTOCOL version must not be empty");
        assert!(!CLIENT.is_empty(), "CLIENT version must not be empty");
        assert!(!PROJECT.is_empty(), "PROJECT version must not be empty");
        assert!(!HOLDER.is_empty(), "HOLDER version must not be empty");
    }

    #[test]
    fn version_format_has_dots() {
        // Basic semver format check: each version should contain at least one dot
        assert!(
            PROTOCOL.contains('.'),
            "PROTOCOL should be semver (contain dots): {PROTOCOL}"
        );
        assert!(
            CLIENT.contains('.'),
            "CLIENT should be semver (contain dots): {CLIENT}"
        );
        assert!(
            PROJECT.contains('.'),
            "PROJECT should be semver (contain dots): {PROJECT}"
        );
        assert!(
            HOLDER.contains('.'),
            "HOLDER should be semver (contain dots): {HOLDER}"
        );
    }

    #[test]
    fn p0d_client_version_at_least_3_5_1() {
        // P0-D originally bumped CLIENT for the runtime release trust-anchor
        // work. The historical floor remains so older release-key clients do
        // not regress below that update line.
        let parts: Vec<u32> = CLIENT
            .split('.')
            .map(|s| s.parse().expect("numeric"))
            .collect();
        let version = (parts[0], parts[1], parts[2]);
        assert!(
            version >= (3, 5, 1),
            "CLIENT must be >= 3.5.1 after P0-D, got {CLIENT}"
        );
    }

    #[test]
    fn p0d_project_version_at_least_3_8_2() {
        let parts: Vec<u32> = PROJECT
            .split('.')
            .map(|s| s.parse().expect("numeric"))
            .collect();
        let version = (parts[0], parts[1], parts[2]);
        assert!(
            version >= (3, 8, 2),
            "PROJECT must be >= 3.8.2 after P0-D, got {PROJECT}"
        );
    }

    #[test]
    fn launcher_contract_is_semver() {
        assert!(!LAUNCHER_CONTRACT.is_empty());
        let parts: Vec<&str> = LAUNCHER_CONTRACT.split('.').collect();
        assert_eq!(
            parts.len(),
            3,
            "LAUNCHER_CONTRACT must be X.Y.Z: {LAUNCHER_CONTRACT}"
        );
    }

    #[test]
    fn version_format_three_parts() {
        // All versions must be parseable as X.Y.Z (three numeric parts)
        for (name, ver) in [
            ("PROTOCOL", PROTOCOL),
            ("CLIENT", CLIENT),
            ("PROJECT", PROJECT),
            ("HOLDER", HOLDER),
            ("WEB_ASSETS", WEB_ASSETS),
        ] {
            let parts: Vec<&str> = ver.split('.').collect();
            assert_eq!(
                parts.len(),
                3,
                "{name} should have three version parts, got: {ver}"
            );
            for part in &parts {
                let _ = part.parse::<u32>().unwrap_or_else(|_| {
                    panic!("{name} version part '{part}' is not a valid number in: {ver}")
                });
            }
        }
    }

    #[test]
    fn web_assets_constant_exists_and_is_semver() {
        assert!(!WEB_ASSETS.is_empty(), "WEB_ASSETS must not be empty");
        let parts: Vec<&str> = WEB_ASSETS.split('.').collect();
        assert_eq!(
            parts.len(),
            3,
            "WEB_ASSETS should be X.Y.Z, got: {WEB_ASSETS}"
        );
        for p in &parts {
            p.parse::<u32>()
                .unwrap_or_else(|_| panic!("bad numeric part: {p}"));
        }
    }

    #[test]
    fn public_release_security_versions_are_bumped() {
        fn semver_tuple(ver: &str) -> (u32, u32, u32) {
            let parts: Vec<u32> = ver
                .split('.')
                .map(|s| s.parse().expect("numeric version part"))
                .collect();
            (parts[0], parts[1], parts[2])
        }

        assert!(semver_tuple(PROTOCOL) >= (3, 25, 0));
        assert!(
            semver_tuple(WEB_ASSETS) >= (3, 26, 0),
            "WEB_ASSETS must retain the authorize-pubkey UI bump"
        );
        assert!(
            semver_tuple(CLIENT) >= (3, 39, 0),
            "CLIENT must retain the authorize-pubkey omtc bump"
        );
        assert!(
            semver_tuple(PROJECT) >= (3, 39, 0),
            "PROJECT must retain the authorize-pubkey project bump"
        );
        assert!(
            semver_tuple(CLIENT) >= (3, 39, 2),
            "CLIENT must include the public-release omtc hardening bump"
        );
        assert!(
            semver_tuple(PROJECT) >= (3, 39, 3),
            "PROJECT must include the public-release hardening bump"
        );
    }

    #[test]
    fn startup_fix_release_line_versions_are_bumped() {
        fn semver_tuple(ver: &str) -> (u32, u32, u32) {
            let parts: Vec<u32> = ver
                .split('.')
                .map(|s| s.parse().expect("numeric version part"))
                .collect();
            (parts[0], parts[1], parts[2])
        }

        assert!(
            semver_tuple(CLIENT) >= (3, 39, 29),
            "CLIENT must include the post-bundle release-line bump"
        );
        assert!(
            semver_tuple(PROJECT) >= (3, 39, 84),
            "PROJECT must include the prod deploy release-line bump"
        );
    }

    #[test]
    fn holder_contract_upgrade_restart_release_line_versions_are_bumped() {
        fn semver_tuple(ver: &str) -> (u32, u32, u32) {
            let parts: Vec<u32> = ver
                .split('.')
                .map(|s| s.parse().expect("numeric version part"))
                .collect();
            (parts[0], parts[1], parts[2])
        }

        assert!(
            semver_tuple(CLIENT) >= (3, 39, 33),
            "CLIENT must include the holder-contract upgrade restart fix"
        );
        assert!(
            semver_tuple(PROJECT) >= (3, 39, 103),
            "PROJECT must include the holder-contract upgrade restart fix"
        );
    }

    #[test]
    fn autostart_runtime_recovery_release_line_versions_are_bumped() {
        fn semver_tuple(ver: &str) -> (u32, u32, u32) {
            let parts: Vec<u32> = ver
                .split('.')
                .map(|s| s.parse().expect("numeric version part"))
                .collect();
            (parts[0], parts[1], parts[2])
        }

        assert!(
            semver_tuple(CLIENT) >= (3, 39, 35),
            "CLIENT must include the takeover-runtime recognition fix"
        );
        assert!(
            semver_tuple(PROJECT) >= (3, 39, 105),
            "PROJECT must include the takeover-runtime recognition fix"
        );
    }

    /// issue #16, old-holder compatibility: the version a running holder
    /// recorded is sorted against THIS build — the previous holder line is
    /// kept (Legacy), anything older or unreadable is not talked to.
    #[test]
    fn holder_version_class_sorts_recorded_versions_against_this_build() {
        use super::HolderVersionClass::{Current, Legacy, Proves, TooOld, Unknown};
        use super::{holder_version_class as class, HOLDER_COMPATIBLE_SINCE, HOLDER_PROOF_SINCE};

        assert_eq!(class(HOLDER), Current);
        assert_eq!(
            class(HOLDER_COMPATIBLE_SINCE),
            Legacy,
            "the previous holder line is kept, not restarted"
        );
        assert_eq!(class(" 1.9.11\n"), Legacy, "the record is trimmed");
        let first_proving_class = if HOLDER_PROOF_SINCE == HOLDER { Current } else { Proves };
        assert_eq!(class(HOLDER_PROOF_SINCE), first_proving_class);
        assert_eq!(class("10.0.0"), Current, "numbers, not text");
        assert_eq!(class("1.9.10"), TooOld);
        assert_eq!(class("1.9.9"), TooOld);
        assert_eq!(class("0.10.0"), TooOld, "numbers, not text");
        assert_eq!(class("1.9.11 "), Legacy, "the record is trimmed");
        for unreadable in [
            "", " ", "unknown", "1.9", "1.9.11.1", "v1.9.11", "1.9.11-beta", "1.x.0", ".9.11",
            "1..1",
        ] {
            assert_eq!(class(unreadable), Unknown, "{unreadable:?}");
        }
    }

    /// issue #16, codex round 6 (P2): a version is `X.Y.Z` only when all
    /// three segments were reached. `1.10` used to read as `1.10.0` — this
    /// build's own HOLDER — and `2` as `2.0.0`: both passed for current.
    #[test]
    fn a_version_needs_all_three_segments() {
        use super::HolderVersionClass::Unknown;
        use super::{holder_version_class as class, version_tuple};
        for not_a_version in ["1.10", "2", "1", "1.10.", "1.", ".", "1..", "1.9.", "1.10.0.0"] {
            assert_eq!(version_tuple(not_a_version), None, "{not_a_version:?}");
            assert_eq!(class(not_a_version), Unknown, "{not_a_version:?}");
        }
        assert_eq!(version_tuple("1.10.0"), Some((1, 10, 0)));
        assert_eq!(version_tuple("0.0.0"), Some((0, 0, 0)));
    }

    /// issue #16, owner's decision (codex round 6, 拍板 ②): the next HOLDER
    /// bump must not turn the holders of the proving line into token-first
    /// holders. Against a raised HOLDER, everything from HOLDER_PROOF_SINCE
    /// up still proves; only the line below it is greeted the old way.
    #[test]
    fn a_raised_holder_keeps_the_proving_line_proving() {
        use super::holder_version_class_in as class_in;
        use super::HolderVersionClass::{Current, Legacy, Proves, TooOld};
        let class = |recorded: &str| class_in(recorded, "1.11.0", "1.10.0", "1.9.11");

        assert_eq!(class("1.11.0"), Ok(Current));
        assert_eq!(class("1.12.0"), Ok(Current), "newer than that build");
        assert_eq!(class("1.10.7"), Ok(Proves));
        assert_eq!(
            class(super::HOLDER_PROOF_SINCE),
            Ok(Proves),
            "the first proving holder proves, where HOLDER stands"
        );
        assert_eq!(class("1.9.11"), Ok(Legacy));
        assert_eq!(class("1.9.10"), Ok(TooOld));
        assert_eq!(class("1.10"), Err(()), "not X.Y.Z: no class at all");
        assert_eq!(class(""), Err(()));

        // When the current holder is the first proving holder, the proving
        // band below it is empty.
        assert_eq!(
            class_in("1.10.0", "1.10.0", "1.10.0", "1.9.11"),
            Ok(Current)
        );
    }

    /// The bounds RULE (issue #16, codex round 7, small item): the Legacy
    /// band may be EMPTY — floor = proof is by design — while a proof line
    /// above this build's HOLDER, a floor above the proof line, or a
    /// constant that does not parse stay rejected. Shared with the
    /// compile-time assert through `holder_bounds_are_valid`, so the rule
    /// cannot drift apart from its assert.
    #[test]
    fn the_holder_bounds_allow_an_empty_legacy_band() {
        use super::holder_bounds_are_valid as ok;
        assert!(
            ok(Some((1, 11, 0)), Some((1, 10, 0)), Some((1, 10, 0))),
            "floor = proof: the Legacy band is empty, and that is by design"
        );
        assert!(
            ok(Some((1, 10, 0)), Some((1, 10, 0)), Some((1, 9, 11))),
            "proof = HOLDER is allowed too"
        );
        assert!(
            !ok(Some((1, 10, 0)), Some((1, 11, 0)), Some((1, 9, 11))),
            "a proof line above this build's HOLDER is not"
        );
        // The arguments are (holder, proof, floor). This line used to pass
        // (1.11.0, 1.11.1, 1.9.11) — a proof line above HOLDER again, which
        // the line above already covers; the floor rule itself was never
        // exercised (issue #16, codex round 8).
        assert!(
            !ok(Some((1, 12, 0)), Some((1, 10, 0)), Some((1, 11, 0))),
            "a floor above the proof line is not (holder 1.12.0, proof 1.10.0, floor 1.11.0)"
        );
        for (holder, proof, floor, which) in [
            (None, Some((1, 10, 0)), Some((1, 9, 11)), "holder"),
            (Some((1, 10, 0)), None, Some((1, 9, 11)), "proof"),
            (Some((1, 10, 0)), Some((1, 10, 0)), None, "floor"),
        ] {
            assert!(!ok(holder, proof, floor), "all three must parse: {which} does not");
        }
        // Today's constants satisfy the rule (the runtime twin of the
        // compile-time assert).
        assert!(ok(
            super::version_tuple(super::HOLDER),
            super::version_tuple(super::HOLDER_PROOF_SINCE),
            super::version_tuple(super::HOLDER_COMPATIBLE_SINCE),
        ));
    }
}
