---- MODULE LocalProfileAdmission ----

CONSTANTS SerializeAdmission, CancelPending
VARIABLES configured, stage
vars == <<configured, stage>>

Init == configured = TRUE /\ stage = "idle"

Lookup ==
    /\ configured /\ stage = "idle"
    /\ stage' = "lookup"
    /\ UNCHANGED configured

Read ==
    /\ configured /\ stage = "lookup"
    /\ stage' = "read"
    /\ UNCHANGED configured

Admit ==
    /\ stage = "read"
    /\ stage' = "connecting"
    /\ UNCHANGED configured

Connect ==
    /\ stage = "connecting"
    /\ stage' = "open"
    /\ UNCHANGED configured

Remove ==
    /\ configured
    /\ (~SerializeAdmission \/ stage # "read")
    /\ configured' = FALSE
    /\ stage' = IF stage = "open" \/ (CancelPending /\ stage \in {"lookup", "connecting"})
                THEN "closed" ELSE stage

Next == Lookup \/ Read \/ Admit \/ Connect \/ Remove
Spec == Init /\ [][Next]_vars

RemovedDoesNotHaveConnection == ~configured => stage \notin {"lookup", "connecting", "open"}
====
