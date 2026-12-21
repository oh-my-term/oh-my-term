---- MODULE ObserverRecovery ----
EXTENDS Naturals

CONSTANT LastFrame
VARIABLES phase, produced, applied, availableFrom, everDirect, replayTarget
vars == <<phase, produced, applied, availableFrom, everDirect, replayTarget>>

Init ==
    /\ phase = "live"
    /\ produced = 0
    /\ applied = 0
    /\ availableFrom = 1
    /\ everDirect = FALSE
    /\ replayTarget = 0

Produce ==
    /\ produced < LastFrame
    /\ produced' = produced + 1
    /\ applied' = IF phase = "live" THEN produced' ELSE applied
    /\ UNCHANGED <<phase, availableFrom, everDirect, replayTarget>>

Detach ==
    /\ phase # "detached"
    /\ phase' = "detached"
    /\ UNCHANGED <<produced, applied, availableFrom, everDirect, replayTarget>>

Direct ==
    /\ phase = "live"
    /\ ~everDirect
    /\ everDirect' = TRUE
    /\ UNCHANGED <<phase, produced, applied, availableFrom, replayTarget>>

Evict ==
    /\ availableFrom <= produced
    /\ availableFrom' = availableFrom + 1
    /\ UNCHANGED <<phase, produced, applied, everDirect, replayTarget>>

Resume ==
    /\ phase = "detached"
    /\ phase' = IF everDirect \/ applied + 1 < availableFrom THEN "snapshot" ELSE "replay"
    /\ replayTarget' = produced
    /\ UNCHANGED <<produced, applied, availableFrom, everDirect>>

ReplayNext ==
    /\ phase = "replay"
    /\ applied < replayTarget
    /\ applied' = applied + 1
    /\ UNCHANGED <<phase, produced, availableFrom, everDirect, replayTarget>>

ReplayDone ==
    /\ phase = "replay"
    /\ applied = replayTarget
    /\ phase' = IF applied = produced THEN "live" ELSE "catch-up"
    /\ UNCHANGED <<applied, produced, availableFrom, everDirect, replayTarget>>

CatchUpNext ==
    /\ phase = "catch-up"
    /\ applied < produced
    /\ applied' = applied + 1
    /\ phase' = IF applied' = produced THEN "live" ELSE "catch-up"
    /\ UNCHANGED <<produced, availableFrom, everDirect, replayTarget>>

Snapshot ==
    /\ phase = "snapshot"
    /\ phase' = "live"
    /\ applied' = produced
    /\ UNCHANGED <<produced, availableFrom, everDirect, replayTarget>>

Next == Produce \/ Detach \/ Direct \/ Evict \/ Resume \/ ReplayNext \/ ReplayDone \/ CatchUpNext \/ Snapshot
Spec == Init /\ [][Next]_vars
LiveHasCurrentBaseline == phase = "live" => applied = produced
RelayReplayOnly == phase = "replay" => ~everDirect
CursorCannotPassProducer == applied <= produced
====
