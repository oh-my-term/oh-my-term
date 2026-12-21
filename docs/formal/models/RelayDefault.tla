---- MODULE RelayDefault ----
CONSTANT UseMasterSwitch
VARIABLES enabled, atCreation, denied

vars == <<enabled, atCreation, denied>>
AccountKinds == {"password", "oauth"}

Init ==
    /\ enabled = TRUE
    /\ atCreation = [kind \in AccountKinds |-> "absent"]
    /\ denied = {}

Toggle ==
    /\ enabled' = ~enabled
    /\ UNCHANGED <<atCreation, denied>>

Create(kind) ==
    /\ atCreation[kind] = "absent"
    /\ atCreation' = [atCreation EXCEPT ![kind] = IF enabled THEN "on" ELSE "off"]
    /\ denied' = IF UseMasterSwitch /\ ~enabled THEN denied \cup {kind} ELSE denied
    /\ UNCHANGED enabled

Next == Toggle \/ (\E kind \in AccountKinds : Create(kind))
Spec == Init /\ [][Next]_vars
NewAccountsKeepTheirDefault == denied = {kind \in AccountKinds : atCreation[kind] = "off"}
====
