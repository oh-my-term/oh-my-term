---- MODULE LeaseRenewal ----
EXTENDS Naturals

CONSTANT AtomicRenew
VARIABLES current, lastId, phase, target, returned
vars == <<current, lastId, phase, target, returned>>

Init == /\ current = 1
        /\ lastId = 1
        /\ phase = "idle"
        /\ target = 0
        /\ returned = 0

Renew ==
    /\ phase = "idle"
    /\ current # 0
    /\ target' = current
    /\ phase' = IF AtomicRenew THEN "done" ELSE "updated"
    /\ returned' = IF AtomicRenew THEN current ELSE 0
    /\ UNCHANGED <<current, lastId>>

ReleaseOrExpire ==
    /\ current # 0
    /\ current' = 0
    /\ UNCHANGED <<lastId, phase, target, returned>>

Acquire ==
    /\ lastId < 3
    /\ current = 0
    /\ lastId' = lastId + 1
    /\ current' = lastId'
    /\ UNCHANGED <<phase, target, returned>>

ReadBack ==
    /\ phase = "updated"
    /\ phase' = "done"
    /\ returned' = current
    /\ UNCHANGED <<current, lastId, target>>

Next == Renew \/ ReleaseOrExpire \/ Acquire \/ ReadBack
Spec == Init /\ [][Next]_vars
SuccessIdentifiesRenewedLease == returned # 0 => returned = target
====
