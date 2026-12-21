---- MODULE RegistrationPolicy ----
CONSTANT SnapshotPolicy
VARIABLES master, method, phase, permitted, everPermitted

vars == <<master, method, phase, permitted, everPermitted>>

Init ==
    /\ master = TRUE
    /\ method = FALSE
    /\ phase = "check-master"
    /\ permitted = FALSE
    /\ everPermitted = FALSE

Reconfigure(open, enabled) ==
    /\ master' = open
    /\ method' = enabled
    /\ everPermitted' = (everPermitted \/ (open /\ enabled))
    /\ UNCHANGED <<phase, permitted>>

CheckMaster ==
    /\ phase = "check-master"
    /\ phase' = IF SnapshotPolicy \/ ~master THEN "done" ELSE "check-method"
    /\ permitted' = (SnapshotPolicy /\ master /\ method)
    /\ UNCHANGED <<master, method, everPermitted>>

CheckMethod ==
    /\ phase = "check-method"
    /\ phase' = "done"
    /\ permitted' = method
    /\ UNCHANGED <<master, method, everPermitted>>

Next == CheckMaster \/ CheckMethod
        \/ (\E open, enabled \in BOOLEAN : Reconfigure(open, enabled))
Spec == Init /\ [][Next]_vars
RequiresARealEnabledPolicy == permitted => everPermitted
====
