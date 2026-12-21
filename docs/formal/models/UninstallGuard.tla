---- MODULE UninstallGuard ----
CONSTANT CheckAgain
VARIABLES phase, scope, record, running
vars == <<phase, scope, record, running>>

Init == /\ phase = "inspect"
        /\ scope \in {"own", "foreign"}
        /\ record \in {"known", "unknown"}
        /\ running \in BOOLEAN

DisableSchedule == /\ phase = "inspect"
                   /\ phase' = IF scope = "own" /\ record = "known"
                               THEN "stop" ELSE "refused"
                   /\ UNCHANGED <<scope, record, running>>

StopPinned == /\ phase = "stop"
              /\ phase' = IF scope = "own" /\ record = "known"
                          THEN "delete" ELSE "refused"
              /\ running' = IF phase' = "delete" THEN FALSE ELSE running
              /\ UNCHANGED <<scope, record>>

ChangeDuringUnregistration == /\ phase = "delete"
                              /\ \/ /\ scope' = "foreign" /\ UNCHANGED <<record, running>>
                                 \/ /\ record' = "unknown" /\ UNCHANGED <<scope, running>>
                                 \/ /\ running' = TRUE /\ UNCHANGED <<scope, record>>
                              /\ UNCHANGED phase

DeleteDirectory == /\ phase = "delete"
                   /\ phase' = IF ~CheckAgain \/ (scope = "own" /\ record = "known" /\ ~running)
                               THEN "removed" ELSE "refused"
                   /\ UNCHANGED <<scope, record, running>>

Done == /\ phase \in {"removed", "refused"}
        /\ UNCHANGED vars

Next == DisableSchedule \/ StopPinned \/ ChangeDuringUnregistration \/ DeleteDirectory \/ Done
Spec == Init /\ [][Next]_vars
OnlySettledInstallRemoved == phase = "removed" => scope = "own" /\ record = "known" /\ ~running
====
