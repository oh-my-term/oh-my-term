---- MODULE OtaCommit ----
CONSTANT CommitBeforeCleanup
VARIABLES health, prior, phase
vars == <<health, prior, phase>>

Init == /\ health = "unconfirmed"
        /\ prior = TRUE
        /\ phase = "ready"

CommitHealthy ==
    /\ phase = (IF CommitBeforeCleanup THEN "ready" ELSE "cleaned")
    /\ phase' = (IF CommitBeforeCleanup THEN "committed" ELSE "done")
    /\ health' = "healthy"
    /\ UNCHANGED prior

PruneRollback ==
    /\ phase = (IF CommitBeforeCleanup THEN "committed" ELSE "ready")
    /\ phase' = (IF CommitBeforeCleanup THEN "done" ELSE "cleaned")
    /\ prior' = FALSE
    /\ UNCHANGED health

Crash ==
    /\ phase \in {"cleaned", "committed"}
    /\ phase' = IF health = "healthy" THEN "committed" ELSE "restart"
    /\ UNCHANGED <<health, prior>>

Next == CommitHealthy \/ PruneRollback \/ Crash
Spec == Init /\ [][Next]_vars
UnconfirmedKeepsKnownGood == health = "unconfirmed" => prior
====
