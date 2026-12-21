---- MODULE AcpStartupError ----
\* acp.rs record_startup_error and finalize_exited. One child, one
\* terminal exit and one diagnosis. Each holds the session state lock.
CONSTANT PreserveExit
VARIABLES state, exited, diagnosed
vars == <<state, exited, diagnosed>>
Init == /\ state = "starting" /\ exited = FALSE /\ diagnosed = FALSE
Exit == /\ ~exited /\ exited' = TRUE /\ state' = "exited"
        /\ UNCHANGED diagnosed
Diagnose == /\ ~diagnosed /\ diagnosed' = TRUE
            /\ state' = IF PreserveExit /\ exited THEN state ELSE "error"
            /\ UNCHANGED exited
Spec == Init /\ [][Exit \/ Diagnose]_vars
ExitIsFinal == exited => state = "exited"
====
