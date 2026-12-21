---- MODULE OtaRollback ----
EXTENDS Naturals

CONSTANT DurableIntent
VARIABLES stage, active, previous, intent, restoreExpected

vars == <<stage, active, previous, intent, restoreExpected>>
Nothing == "none"
Old == "last-good"
Bad == "failed-update"

\* The updater may have started with an embedded fallback instead of a disk tree.
Init ==
    /\ stage = "health"
    /\ active = Bad
    /\ previous \in {Nothing, Old}
    /\ intent = "unset"
    /\ restoreExpected = (previous = Old)

Boot ==
    /\ stage = "health"
    /\ stage' = "quarantine"
    /\ intent' = IF DurableIntent /\ intent = "unset"
                 THEN IF previous = Old THEN "restore" ELSE "embedded"
                 ELSE intent
    /\ UNCHANGED <<active, previous, restoreExpected>>

Quarantine ==
    /\ stage = "quarantine"
    /\ stage' = "restore"
    /\ active' = IF intent = "restore" /\ previous = Nothing
                 THEN active ELSE Nothing
    /\ UNCHANGED <<previous, intent, restoreExpected>>

Restore ==
    /\ stage = "restore"
    /\ stage' = "commit"
    /\ active' = IF previous = Old THEN Old ELSE active
    /\ previous' = Nothing
    /\ UNCHANGED <<intent, restoreExpected>>

Crash ==
    /\ stage \in {"quarantine", "restore", "commit"}
    /\ stage' = "health"
    /\ UNCHANGED <<active, previous, intent, restoreExpected>>

Commit ==
    /\ stage = "commit"
    /\ stage' = "rolled-back"
    /\ intent' = "unset"
    /\ UNCHANGED <<active, previous, restoreExpected>>

Next == Boot \/ Quarantine \/ Restore \/ Crash \/ Commit
Spec == Init /\ [][Next]_vars
ReleaseSurvivesRollback ==
    /\ (~restoreExpected \/ active = Old \/ previous = Old)
    /\ (stage # "rolled-back" \/ active # Bad)
====
