---- MODULE AutostartPause ----
EXTENDS Naturals

CONSTANT RetryChecksTransport
VARIABLES attempts, paused, running, readable, phase
vars == <<attempts, paused, running, readable, phase>>

Init == /\ attempts = 0
        /\ paused = FALSE
        /\ running = TRUE
        /\ readable = FALSE
        /\ phase = "ready"

PauseSchedule == /\ phase \in {"ready", "failed"}
                 /\ attempts < 2
                 /\ attempts' = attempts + 1
                 /\ paused' = TRUE
                 /\ phase' = IF paused /\ ~RetryChecksTransport THEN "success" ELSE "stop"
                 /\ UNCHANGED <<running, readable>>

StopTransport == /\ phase = "stop"
                 /\ phase' = IF readable THEN "success" ELSE "failed"
                 /\ running' = running /\ ~readable
                 /\ UNCHANGED <<attempts, paused, readable>>

RepairRecord == /\ phase = "failed" /\ ~readable
                /\ readable' = TRUE
                /\ UNCHANGED <<attempts, paused, running, phase>>

Next == PauseSchedule \/ StopTransport \/ RepairRecord
Spec == Init /\ [][Next]_vars

SuccessfulPauseStoppedTransport == phase = "success" => paused /\ ~running
====
