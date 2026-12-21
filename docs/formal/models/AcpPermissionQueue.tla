---- MODULE AcpPermissionQueue ----
EXTENDS Naturals
\* Models three v5.5.0 ACP state boundaries in crates/omtc/src/acp.rs:
\* 1. Sleeping wake vs permission downgrade serialization (mode_lock -> resume_lock,
\*    perm_mode_rev + pending_downgrade_mode + mode_downgrade_blocked).
\* 2. Online (awake) permission downgrade: blocking prompts & withholding uiMode
\*    confirmation until the agent confirms the restrictive mode RPC (fail closed).
\* 3. Split queue persistence (persist_lock): disk commit + dir sync completes BEFORE
\*    mutating in-memory queued_prompts so concurrent reconnect snapshots never see
\*    uncommitted queue deletions and crashes never replay confirmed-cancelled prompts.

CONSTANTS SerializeWakeAndMode, BlockPromptsDuringOnlineDowngrade, PersistBeforeQueueConfirm

VARIABLES
    uiMode,                    \* "yolo" | "ask"
    agentMode,                 \* "yolo" | "ask"
    sleeping,                  \* BOOLEAN
    wakeInFlight,              \* BOOLEAN
    wakeTarget,                \* "none" | "yolo" | "ask"
    wakeRev,                   \* 0..2
    permRev,                   \* 0..2
    onlineDowngradeInFlight,   \* BOOLEAN
    downgradeBlocked,          \* BOOLEAN
    promptedInYoloWhileAsk,    \* BOOLEAN
    memQueued,                 \* BOOLEAN (queued prompt visible in memory / snapshots)
    diskQueued,                \* BOOLEAN (queued prompt durable on disk)
    queueOpInFlight,           \* BOOLEAN (cancel/dequeue disk write in progress)
    dispatchedOrCancelled,     \* BOOLEAN (viewer saw cancel OR prompt was dispatched)
    sawUncommittedSnapshot,    \* BOOLEAN (reconnect snapshot saw deletion not on disk)
    replayedGhost              \* BOOLEAN (crash restored a prompt already confirmed cancelled/dispatched)

vars == <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev, permRev,
          onlineDowngradeInFlight, downgradeBlocked, promptedInYoloWhileAsk,
          memQueued, diskQueued, queueOpInFlight, dispatchedOrCancelled,
          sawUncommittedSnapshot, replayedGhost>>

Init ==
    /\ uiMode = "yolo"
    /\ agentMode = "yolo"
    /\ sleeping = TRUE
    /\ wakeInFlight = FALSE
    /\ wakeTarget = "none"
    /\ wakeRev = 0
    /\ permRev = 0
    /\ onlineDowngradeInFlight = FALSE
    /\ downgradeBlocked = FALSE
    /\ promptedInYoloWhileAsk = FALSE
    /\ memQueued = TRUE
    /\ diskQueued = TRUE
    /\ queueOpInFlight = FALSE
    /\ dispatchedOrCancelled = FALSE
    /\ sawUncommittedSnapshot = FALSE
    /\ replayedGhost = FALSE

\* Normal wake starts while sleeping, capturing the current mode target.
StartWake ==
    /\ sleeping
    /\ ~wakeInFlight
    /\ wakeInFlight' = TRUE
    /\ wakeTarget' = IF downgradeBlocked THEN "ask" ELSE uiMode
    /\ wakeRev' = permRev
    /\ UNCHANGED <<uiMode, agentMode, sleeping, permRev, onlineDowngradeInFlight,
                   downgradeBlocked, promptedInYoloWhileAsk, memQueued, diskQueued,
                   queueOpInFlight, dispatchedOrCancelled, sawUncommittedSnapshot,
                   replayedGhost>>

\* Viewer downgrades permission mode from yolo -> ask while sleeping.
ViewerDowngradeWhileSleeping ==
    /\ sleeping
    /\ uiMode = "yolo"
    /\ permRev < 2
    /\ (SerializeWakeAndMode => ~wakeInFlight)
    /\ uiMode' = "ask"
    /\ permRev' = permRev + 1
    /\ UNCHANGED <<agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   onlineDowngradeInFlight, downgradeBlocked, promptedInYoloWhileAsk,
                   memQueued, diskQueued, queueOpInFlight, dispatchedOrCancelled,
                   sawUncommittedSnapshot, replayedGhost>>

\* Wake finishes and tries to commit child as awake.
FinishWakeSuccess ==
    /\ wakeInFlight
    /\ IF SerializeWakeAndMode
       THEN /\ wakeRev = permRev
            /\ agentMode' = wakeTarget
            /\ uiMode' = wakeTarget
            /\ sleeping' = FALSE
            /\ wakeInFlight' = FALSE
            /\ wakeTarget' = "none"
            /\ downgradeBlocked' = FALSE
       ELSE \* Old bug: ignores permRev drift and unconditionally clears blocked.
            /\ agentMode' = wakeTarget
            /\ sleeping' = FALSE
            /\ wakeInFlight' = FALSE
            /\ wakeTarget' = "none"
            /\ downgradeBlocked' = FALSE
            /\ UNCHANGED uiMode
    /\ UNCHANGED <<wakeRev, permRev, onlineDowngradeInFlight, promptedInYoloWhileAsk,
                   memQueued, diskQueued, queueOpInFlight, dispatchedOrCancelled,
                   sawUncommittedSnapshot, replayedGhost>>

\* Wake fails to confirm ask downgrade: stays sleeping with downgradeBlocked = TRUE.
FinishWakeDowngradeRefused ==
    /\ wakeInFlight
    /\ wakeTarget = "ask"
    /\ sleeping' = TRUE
    /\ wakeInFlight' = FALSE
    /\ wakeTarget' = "none"
    /\ downgradeBlocked' = TRUE
    /\ UNCHANGED <<uiMode, agentMode, wakeRev, permRev, onlineDowngradeInFlight,
                   promptedInYoloWhileAsk, memQueued, diskQueued, queueOpInFlight,
                   dispatchedOrCancelled, sawUncommittedSnapshot, replayedGhost>>

\* Online (awake) viewer requests downgrade yolo -> ask.
StartOnlineDowngrade ==
    /\ ~sleeping
    /\ ~onlineDowngradeInFlight
    /\ ~downgradeBlocked
    /\ agentMode = "yolo"
    /\ permRev < 2
    /\ onlineDowngradeInFlight' = TRUE
    /\ permRev' = permRev + 1
    /\ IF BlockPromptsDuringOnlineDowngrade
       THEN \* Fixed: do NOT advertise "ask" yet while agent RPC is in flight.
            UNCHANGED uiMode
       ELSE \* Old bug: advertises "ask" immediately before agent confirms.
            uiMode' = "ask"
    /\ UNCHANGED <<agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   downgradeBlocked, promptedInYoloWhileAsk, memQueued, diskQueued,
                   queueOpInFlight, dispatchedOrCancelled, sawUncommittedSnapshot,
                   replayedGhost>>

FinishOnlineDowngradeOk ==
    /\ ~sleeping
    /\ onlineDowngradeInFlight
    /\ onlineDowngradeInFlight' = FALSE
    /\ agentMode' = "ask"
    /\ uiMode' = "ask"
    /\ downgradeBlocked' = FALSE
    /\ UNCHANGED <<sleeping, wakeInFlight, wakeTarget, wakeRev, permRev,
                   promptedInYoloWhileAsk, memQueued, diskQueued, queueOpInFlight,
                   dispatchedOrCancelled, sawUncommittedSnapshot, replayedGhost>>

FinishOnlineDowngradeRefused ==
    /\ ~sleeping
    /\ onlineDowngradeInFlight
    /\ onlineDowngradeInFlight' = FALSE
    /\ uiMode' = "yolo"
    /\ downgradeBlocked' = TRUE
    /\ UNCHANGED <<agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev, permRev,
                   promptedInYoloWhileAsk, memQueued, diskQueued, queueOpInFlight,
                   dispatchedOrCancelled, sawUncommittedSnapshot, replayedGhost>>

\* A prompt is sent when awake and permitted by current guards.
SendPrompt ==
    /\ ~sleeping
    /\ ~downgradeBlocked
    /\ (BlockPromptsDuringOnlineDowngrade => ~onlineDowngradeInFlight)
    /\ promptedInYoloWhileAsk' = (promptedInYoloWhileAsk \/ (uiMode = "ask" /\ agentMode = "yolo"))
    /\ UNCHANGED <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   permRev, onlineDowngradeInFlight, downgradeBlocked, memQueued,
                   diskQueued, queueOpInFlight, dispatchedOrCancelled,
                   sawUncommittedSnapshot, replayedGhost>>

\* Split queue cancel/dequeue: Step 1 starts disk persistence.
BeginQueueCancelOrDequeue ==
    /\ memQueued
    /\ ~queueOpInFlight
    /\ queueOpInFlight' = TRUE
    /\ IF PersistBeforeQueueConfirm
       THEN \* Fixed: leave memQueued untouched until durable disk commit succeeds.
            UNCHANGED memQueued
       ELSE \* Old bug: removes from memQueued before disk commit finishes.
            memQueued' = FALSE
    /\ UNCHANGED <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   permRev, onlineDowngradeInFlight, downgradeBlocked,
                   promptedInYoloWhileAsk, diskQueued, dispatchedOrCancelled,
                   sawUncommittedSnapshot, replayedGhost>>

\* Step 2a: Disk commit + dir sync succeeds; commit memory & notify viewer/dispatch.
FinishQueuePersistOk ==
    /\ queueOpInFlight
    /\ queueOpInFlight' = FALSE
    /\ diskQueued' = FALSE
    /\ memQueued' = FALSE
    /\ dispatchedOrCancelled' = TRUE
    /\ UNCHANGED <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   permRev, onlineDowngradeInFlight, downgradeBlocked,
                   promptedInYoloWhileAsk, sawUncommittedSnapshot, replayedGhost>>

\* Step 2b: Disk commit or Unix dir sync fails.
FinishQueuePersistFail ==
    /\ queueOpInFlight
    /\ queueOpInFlight' = FALSE
    /\ IF PersistBeforeQueueConfirm
       THEN \* Fixed: memory was never mutated, viewer never confirmed.
            UNCHANGED <<memQueued, diskQueued, dispatchedOrCancelled>>
       ELSE \* Old bug: either viewer already saw snapshot or dispatch proceeded.
            /\ memQueued' = FALSE
            /\ dispatchedOrCancelled' = TRUE
            /\ UNCHANGED diskQueued
    /\ UNCHANGED <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   permRev, onlineDowngradeInFlight, downgradeBlocked,
                   promptedInYoloWhileAsk, sawUncommittedSnapshot, replayedGhost>>

\* Concurrent viewer reconnect captures an authoritative snapshot of memQueued.
ReconnectSnapshot ==
    /\ sawUncommittedSnapshot' = (sawUncommittedSnapshot \/ (~memQueued /\ diskQueued))
    /\ UNCHANGED <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   permRev, onlineDowngradeInFlight, downgradeBlocked,
                   promptedInYoloWhileAsk, memQueued, diskQueued, queueOpInFlight,
                   dispatchedOrCancelled, replayedGhost>>

\* Crash and reload from disk snapshot.
CrashAndReload ==
    /\ memQueued' = diskQueued
    /\ queueOpInFlight' = FALSE
    /\ replayedGhost' = (replayedGhost \/ (dispatchedOrCancelled /\ diskQueued))
    /\ UNCHANGED <<uiMode, agentMode, sleeping, wakeInFlight, wakeTarget, wakeRev,
                   permRev, onlineDowngradeInFlight, downgradeBlocked,
                   promptedInYoloWhileAsk, diskQueued, dispatchedOrCancelled,
                   sawUncommittedSnapshot>>

Next ==
    \/ StartWake
    \/ ViewerDowngradeWhileSleeping
    \/ FinishWakeSuccess
    \/ FinishWakeDowngradeRefused
    \/ StartOnlineDowngrade
    \/ FinishOnlineDowngradeOk
    \/ FinishOnlineDowngradeRefused
    \/ SendPrompt
    \/ BeginQueueCancelOrDequeue
    \/ FinishQueuePersistOk
    \/ FinishQueuePersistFail
    \/ ReconnectSnapshot
    \/ CrashAndReload

Spec == Init /\ [][Next]_vars

NoUnconfirmedYoloPrompt == ~promptedInYoloWhileAsk
NoUncommittedQueueSnapshot == ~sawUncommittedSnapshot
NoGhostQueuedReplay == ~replayedGhost
====
