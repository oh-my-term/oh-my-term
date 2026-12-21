---- MODULE OtaQuarantine ----
CONSTANT RestoreAndCommitFirst
VARIABLES active, previous, pending, official, phase

vars == <<active, previous, pending, official, phase>>

\* The process died after active -> previous, before pending -> active.
Init == /\ active = "none"
        /\ previous = "last-good"
        /\ pending = TRUE
        /\ official = "swapping"
        /\ phase = "check"

Restore ==
    /\ RestoreAndCommitFirst
    /\ phase = "check"
    /\ active' = "last-good"
    /\ previous' = "none"
    /\ phase' = "restored"
    /\ UNCHANGED <<pending, official>>

RemovePending ==
    /\ phase = (IF RestoreAndCommitFirst THEN "settled" ELSE "check")
    /\ pending' = FALSE
    /\ phase' = (IF RestoreAndCommitFirst THEN "done" ELSE "removed")
    /\ UNCHANGED <<active, previous, official>>

MarkRolledBack ==
    /\ phase = (IF RestoreAndCommitFirst THEN "restored" ELSE "removed")
    /\ official' = "rolled-back"
    /\ phase' = (IF RestoreAndCommitFirst THEN "settled" ELSE "done")
    /\ UNCHANGED <<active, previous, pending>>

Restart ==
    /\ phase \in {"restored", "removed", "settled"}
    /\ phase' = IF official = "rolled-back" THEN "settled"
                 ELSE IF pending THEN "check" ELSE "ambiguous"
    /\ UNCHANGED <<active, previous, pending, official>>

Next == Restore \/ RemovePending \/ MarkRolledBack \/ Restart
Spec == Init /\ [][Next]_vars
RolledBackIsUsable == official = "rolled-back" => active = "last-good"
RestartCanIdentifyPhase == phase # "ambiguous"
====
