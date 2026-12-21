---- MODULE AcpHistoryCache ----
EXTENDS Naturals, FiniteSets

\* The cache owns its current epoch. A tab captures it before sending sync.
\* Only a complete snapshot can move the head. Receipt, disconnect and the
\* IndexedDB transaction are separate; a transaction may fail without writes.
\* Two tabs, three epochs, two sequences, four body identities. a1 is reused
\* when C proves that sequence 1 was restored from A. B and C otherwise fork.
CONSTANTS RefreshAfterReply, RetainFailedWrite, KeepFloor, PreservePreviousEpoch,
          CheckSubscription, CompareBase, WaitForComplete, KeepLocalBodies, GateKeyVersion
VARIABLES scenario, phase, cached, displayed, retry, missing, floor,
          active, authority, archives, required, pending, version, oldConnected
vars == <<scenario, phase, cached, displayed, retry, missing, floor, active,
          authority, archives, required, pending, version, oldConnected>>
view == <<cached, displayed, retry, missing, floor>>
history == <<active, authority, archives, required, pending>>
layout == <<version, oldConnected>>
tabs == {"left", "right"}
none == [base |-> "", target |-> "", phase |-> "idle"]
current(epoch) ==
    CASE epoch = "A" -> {"a1", "a2"} [] epoch = "B" -> {"b1"} [] OTHER -> {"a1", "c2"}
available == current(active) \cup archives

Init ==
    /\ scenario \in {"page", "write", "floor", "epoch", "keys"}
    /\ phase = 0 /\ cached = {1} /\ displayed = {} /\ retry = {} /\ missing = {}
    /\ floor = 1 /\ active = "A" /\ authority = "A" /\ archives = {}
    /\ required = current("A")
    /\ pending = [tab \in tabs |-> none] /\ version = 2 /\ oldConnected = TRUE

ReadPage ==
    /\ scenario = "page" /\ phase = 0 /\ phase' = 1 /\ displayed' = cached
    /\ UNCHANGED <<scenario, cached, retry, missing, floor, history, layout>>
FillCache ==
    /\ scenario = "page" /\ phase = 1 /\ phase' = 2 /\ cached' = {2}
    /\ UNCHANGED <<scenario, displayed, retry, missing, floor, history, layout>>
EmptyReply ==
    /\ scenario = "page" /\ phase = 2 /\ phase' = 3
    /\ displayed' = IF RefreshAfterReply THEN cached ELSE displayed
    /\ UNCHANGED <<scenario, cached, retry, missing, floor, history, layout>>

QuotaAbort ==
    /\ scenario = "write" /\ phase = 0 /\ phase' = 1 /\ cached' = {}
    /\ retry' = IF RetainFailedWrite THEN {1} ELSE {}
    /\ missing' \in {{}, {4}}
    /\ UNCHANGED <<scenario, displayed, floor, history, layout>>
SaveNewRows ==
    /\ scenario = "write" /\ phase = 1 /\ phase' = 2
    /\ cached' = retry \cup {2, 3} /\ retry' = {}
    /\ UNCHANGED <<scenario, displayed, missing, floor, history, layout>>

ReceiveLiveFloor ==
    /\ scenario = "floor" /\ phase = 0 /\ phase' = 1 /\ floor' = 3
    /\ UNCHANGED <<scenario, cached, displayed, retry, missing, history, layout>>
OlderPageReply ==
    /\ scenario = "floor" /\ phase = 1 /\ phase' = 2
    /\ floor' = IF KeepFloor THEN floor ELSE 2
    /\ UNCHANGED <<scenario, cached, displayed, retry, missing, history, layout>>

SendSync(tab) ==
    LET next == IF tab = "left" THEN "B" ELSE "C" IN
    /\ pending[tab] = none /\ next # active /\ ~(current(next) \subseteq required)
    /\ pending' = [pending EXCEPT ![tab] = [base |-> active, target |-> next, phase |-> "sent"]]
    /\ UNCHANGED <<scenario, phase, view, active, authority, archives, required, layout>>

Begin(tab) ==
    /\ pending[tab].phase = "sent"
    /\ pending' = [pending EXCEPT ![tab].phase = "begun"]
    /\ active' = IF WaitForComplete THEN active ELSE pending[tab].target
    /\ UNCHANGED <<scenario, phase, view, authority, archives, required, layout>>

Disconnect(tab) ==
    /\ pending[tab] # none
    /\ pending' = [pending EXCEPT ![tab] = none]
    /\ UNCHANGED <<scenario, phase, view, active, authority, archives, required, layout>>

Finish(tab) ==
    LET selected == pending[tab].target
        added == current(selected) \ required
        checked == pending[tab].base = authority
        publish == (checked \/ ~CompareBase) /\ Cardinality(required \cup added) <= 4
    IN
    /\ pending[tab].phase = "begun"
    /\ pending' = [pending EXCEPT ![tab] = none]
    /\ active' = IF publish THEN selected ELSE active
    /\ authority' = IF publish /\ checked THEN selected ELSE authority
    /\ required' = IF publish THEN required \cup added ELSE required
    /\ archives' = IF publish /\ PreservePreviousEpoch THEN available \ current(selected) ELSE archives
    /\ UNCHANGED <<scenario, phase, view, layout>>

LateSave(tab) ==
    /\ pending[tab] # none
    /\ active' = IF CheckSubscription THEN active ELSE pending[tab].target
    /\ UNCHANGED <<scenario, phase, view, authority, archives, required, pending, layout>>

TrimThenDeviceEvicts ==
    /\ phase = 0 /\ phase' = 1
    /\ cached' = IF KeepLocalBodies THEN cached ELSE {}
    /\ floor' = 2
    /\ UNCHANGED <<scenario, displayed, retry, missing, history, layout>>

OpenV3 ==
    /\ version = 2 /\ version' = 3
    /\ oldConnected' = ~GateKeyVersion
    /\ UNCHANGED <<scenario, phase, view, history>>
WriteOldKey ==
    /\ oldConnected /\ version = 3 /\ phase = 0 /\ phase' = 1
    /\ UNCHANGED <<scenario, view, history, layout>>

EpochNext ==
    \/ \E tab \in tabs : SendSync(tab) \/ Begin(tab) \/ Disconnect(tab) \/ Finish(tab) \/ LateSave(tab)
    \/ TrimThenDeviceEvicts
Next ==
    \/ ReadPage \/ FillCache \/ EmptyReply \/ QuotaAbort \/ SaveNewRows \/ ReceiveLiveFloor \/ OlderPageReply
    \/ scenario = "epoch" /\ EpochNext
    \/ scenario = "keys" /\ (OpenV3 \/ WriteOldKey)
Spec == Init /\ [][Next]_vars

NearestArchiveAfterReply == (scenario = "page" /\ phase = 3) => displayed = cached
RejectedRowRetried == (scenario = "write" /\ phase = 2) => {1} \subseteq cached
LiveFloorMonotone == (scenario = "floor" /\ phase > 0) => floor = 3
OldEpochStillAvailable == scenario = "epoch" => required \subseteq available
CompleteBeforePublishing == scenario = "epoch" => active = authority
OrdinaryWritesKeepActiveEpoch == scenario = "epoch" => active = authority
KnownBaseBeforePublishing == scenario = "epoch" => active = authority
ReuseWithoutDoubleCharge == scenario = "epoch" => current(active) \cap archives = {}
DeviceEvictionKeepsLocalBody == (scenario = "epoch" /\ floor = 2) => 1 \in cached
OneKeyVersion == scenario = "keys" => phase = 0
====
