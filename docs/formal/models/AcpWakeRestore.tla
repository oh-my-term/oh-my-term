---- MODULE AcpWakeRestore ----
EXTENDS Naturals

CONSTANTS KeepNativeEvidence, IsolateConfig, PreserveOmittedConfig,
          UseLatestPermission, UseLatestModel, KeepPendingPrivate, KeepFailedQueue,
          RecheckBeforeSend, KeepQueueUntilAdmission, JournalBeforeWrite, HonorQueuedCancellation
VARIABLE wake

(* acp.rs: plan_mode_restore, record_agent_settings, commit_resume_settings,
   drain_next_queued_prompt. One conversation, one queued prompt and at most
   two wake attempts. Each frame is an already decoded current-generation RPC
   result or notification. Prep has not changed the snapshot. Armed is the
   persisted journal, before the first accepted stdin byte. A notification can
   arrive while an armed prompt is waiting for its first byte. A crash with a
   journal preserves the unknown prompt until a viewer explicitly acts on it.
   "none" is an omitted readout; "unknown" means the
   adapter declared a native mode but did not supply a usable current value. *)
StoredConfig == <<"model", 0>>
OmittedConfig == <<"none", 0>>
Reports ==
    {<<"none", "none", "none">>, <<"empty", "none", "none">>,
     <<"model", "none", "old">>, <<"model", "none", "other">>,
     <<"permission", "unknown", "none">>, <<"permission", "yolo", "none">>,
     <<"none", "ask", "none">>, <<"none", "yolo", "none">>,
     <<"none", "none", "other">>}

Init ==
    \E priorNative \in BOOLEAN, savedPermission \in {"ask", "yolo"} :
        wake = [phase |-> "sleeping", gen |-> 0, priorNative |-> priorNative,
                oldPermission |-> savedPermission, savedPermission |-> savedPermission,
                target |-> "none", readPermission |-> "none", modeAck |-> FALSE,
                readModel |-> "none", modelAck |-> FALSE, savedModel |-> "old",
                committedModel |-> "old", permissionAtCommit |-> FALSE,
                sent |-> FALSE, authorized |-> FALSE, started |-> FALSE,
                dispatch |-> "idle", durableQueue |-> TRUE, journal |-> FALSE,
                durableSent |-> FALSE, recoveredUnknown |-> FALSE, queued |-> TRUE,
                cancelled |-> FALSE, explicitlyRemoved |-> FALSE, staged |-> OmittedConfig, saved |-> StoredConfig,
                committedConfig |-> StoredConfig]

StartWake ==
    /\ wake.phase = "sleeping"
    /\ wake.gen < 2
    /\ wake' = [wake EXCEPT !.phase = "loading", !.gen = @ + 1,
                             !.target = "ask", !.staged = OmittedConfig,
                             !.readPermission = "none", !.readModel = "none",
                             !.modeAck = FALSE, !.modelAck = FALSE,
                             !.savedPermission = IF KeepPendingPrivate THEN @ ELSE "ask"]

Observe(frame) ==
    [wake EXCEPT !.staged = IF frame[1] = "none" THEN @ ELSE <<frame[1], wake.gen>>,
                 !.readPermission = IF frame[2] = "none" THEN @ ELSE frame[2],
                 !.readModel = IF frame[3] = "none" THEN @ ELSE frame[3]]

Update(gen, frame) ==
    /\ wake.phase \in {"loading", "confirming", "awake"}
    /\ IF IsolateConfig
       THEN /\ gen = wake.gen
            /\ wake' = Observe(frame)
       ELSE /\ wake.phase = "confirming" /\ frame[1] # "none"
            /\ wake' = [wake EXCEPT !.saved = <<frame[1], gen>>]

LoadReply(frame) ==
    /\ wake.phase = "loading"
    /\ wake' = [Observe(frame) EXCEPT !.phase = "confirming"]

NeedsConfirmation ==
    wake.priorNative \/ wake.readPermission # "none"

PermissionMatches ==
    ~NeedsConfirmation \/ wake.readPermission = wake.target

AcceptRestriction ==
    /\ wake.phase = "confirming"
    /\ NeedsConfirmation
    /\ wake' = [wake EXCEPT !.modeAck = TRUE, !.readPermission = wake.target]

AcceptModel ==
    /\ wake.phase = "confirming"
    /\ wake' = [wake EXCEPT !.modelAck = TRUE, !.readModel = "wanted"]

FailWake ==
    /\ wake.phase \in {"loading", "confirming"}
    /\ wake' = [wake EXCEPT !.phase = "sleeping", !.staged = OmittedConfig,
                             !.queued = IF KeepFailedQueue THEN @ ELSE FALSE,
                             !.durableQueue = IF KeepFailedQueue THEN @ ELSE FALSE]

FinishWake ==
    /\ wake.phase = "confirming"
    /\ LET required ==
               IF KeepNativeEvidence THEN NeedsConfirmation
               ELSE IF wake.staged = OmittedConfig THEN wake.priorNative
                    ELSE wake.staged[1] = "permission"
       IN required =>
              IF UseLatestPermission THEN wake.readPermission = wake.target
              ELSE wake.modeAck
    /\ wake' = [wake EXCEPT !.phase = "awake", !.savedPermission = wake.target,
                             !.saved = IF wake.staged # OmittedConfig THEN wake.staged
                                       ELSE IF PreserveOmittedConfig THEN @ ELSE OmittedConfig,
                             !.committedConfig = IF wake.staged = OmittedConfig THEN StoredConfig
                                                 ELSE wake.staged,
                             !.committedModel = wake.readModel,
                             !.permissionAtCommit = PermissionMatches,
                             !.savedModel = IF ~UseLatestModel /\ wake.modelAck
                                             THEN "wanted" ELSE wake.readModel]

TakeWriteOrder ==
    /\ wake.phase = "awake" /\ wake.queued /\ wake.dispatch = "idle"
    /\ wake' = [wake EXCEPT !.dispatch = "waiting",
                             !.durableQueue = IF KeepQueueUntilAdmission THEN @ ELSE FALSE]

PipeReady ==
    /\ wake.dispatch = "waiting"
    /\ wake' = [wake EXCEPT !.dispatch = "prepared"]

RejectAdmission ==
    /\ wake.dispatch \in {"prepared", "armed"} /\ ~PermissionMatches
    /\ wake' = [wake EXCEPT !.dispatch = "idle", !.durableQueue = TRUE, !.journal = FALSE]

Admit ==
    /\ wake.dispatch = "prepared"
    /\ PermissionMatches
    /\ wake' = [wake EXCEPT !.dispatch = "armed",
                             !.durableQueue = FALSE,
                             !.journal = JournalBeforeWrite]

FirstWrite ==
    /\ wake.dispatch = "armed"
    /\ RecheckBeforeSend => PermissionMatches
    /\ wake' = [wake EXCEPT !.dispatch = "writing", !.queued = FALSE, !.started = TRUE,
                             !.authorized = PermissionMatches]

CancelBeforeFirstByte ==
    /\ wake.dispatch \in {"waiting", "prepared", "armed"}
    /\ ~wake.cancelled
    /\ wake' = IF HonorQueuedCancellation
              THEN [wake EXCEPT !.dispatch = "cancelled", !.queued = FALSE,
                                !.durableQueue = FALSE, !.journal = FALSE, !.cancelled = TRUE]
              ELSE [wake EXCEPT !.cancelled = TRUE]

FinishWrite ==
    /\ wake.dispatch = "writing"
    /\ wake' = [wake EXCEPT !.dispatch = "sent", !.sent = TRUE]

PersistHistory ==
    /\ wake.dispatch = "sent" /\ ~wake.durableSent
    /\ wake' = [wake EXCEPT !.durableSent = TRUE, !.journal = FALSE]

PowerLoss ==
    /\ wake.phase = "awake"
    /\ wake' = [wake EXCEPT !.phase = "recovered", !.dispatch = "idle",
                             !.queued = wake.durableQueue, !.recoveredUnknown = wake.journal]

RemoveUnknown ==
    /\ wake.phase = "recovered" /\ wake.recoveredUnknown
    /\ wake' = [wake EXCEPT !.recoveredUnknown = FALSE, !.explicitlyRemoved = TRUE,
                             !.journal = FALSE]

ResendUnknown ==
    /\ wake.phase = "recovered" /\ wake.recoveredUnknown
    /\ wake' = [wake EXCEPT !.recoveredUnknown = FALSE, !.durableQueue = TRUE,
                             !.queued = TRUE, !.journal = FALSE,
                             !.started = FALSE, !.sent = FALSE]

Next ==
    \/ StartWake
    \/ \E gen \in 0..wake.gen, frame \in Reports : Update(gen, frame)
    \/ \E frame \in Reports : LoadReply(frame)
    \/ AcceptRestriction
    \/ AcceptModel
    \/ FailWake
    \/ FinishWake
    \/ TakeWriteOrder
    \/ PipeReady
    \/ RejectAdmission
    \/ Admit
    \/ FirstWrite
    \/ CancelBeforeFirstByte
    \/ FinishWrite
    \/ PersistHistory
    \/ PowerLoss
    \/ RemoveUnknown
    \/ ResendUnknown

Spec == Init /\ [][Next]_wake

ConfirmedBeforeContinue ==
    /\ wake.started => wake.authorized
    /\ wake.phase = "awake" => wake.savedPermission = "ask"

LatestPermissionAtCommit ==
    wake.phase = "awake" => wake.permissionAtCommit

PendingPermissionIsPrivate ==
    wake.phase \in {"sleeping", "loading", "confirming"} =>
        wake.savedPermission = wake.oldPermission

LatestModelAtCommit ==
    wake.phase = "awake" => wake.savedModel = wake.committedModel

QueuedUntilContinue ==
    wake.durableQueue \/ wake.journal \/ wake.durableSent \/ wake.dispatch = "armed"
    \/ wake.cancelled \/ wake.explicitlyRemoved

JournalOwnsDispatch ==
    wake.started => wake.journal \/ wake.durableSent \/ wake.explicitlyRemoved

CancelledClaimDoesNotSend == wake.cancelled => ~wake.started /\ ~wake.queued /\ ~wake.journal

RecoveredQueueDoesNotReplay == wake.phase = "recovered" /\ wake.recoveredUnknown => ~wake.queued

OnlyCommittedConfig ==
    wake.saved = IF wake.phase \in {"awake", "recovered"} THEN wake.committedConfig ELSE StoredConfig
====
