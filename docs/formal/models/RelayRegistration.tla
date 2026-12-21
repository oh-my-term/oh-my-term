---- MODULE RelayRegistration ----
EXTENDS Naturals

CONSTANT SerializeRegistration
Sockets == 1..2
NoSocket == 0

VARIABLES started, claimed, ready, retired, gate, local, database
vars == <<started, claimed, ready, retired, gate, local, database>>

Init ==
    /\ started = {}
    /\ claimed = {}
    /\ ready = {}
    /\ retired = {}
    /\ gate = NoSocket
    /\ local = NoSocket
    /\ database = NoSocket

\* One device on one node. Each successful database claim has a distinct
\* epoch, represented by its claiming socket. The gate spans DB and publish.
Start(c) ==
    /\ c \notin started
    /\ ~SerializeRegistration \/ gate = NoSocket
    /\ started' = started \cup {c}
    /\ gate' = IF SerializeRegistration THEN c ELSE gate
    /\ local' = IF SerializeRegistration THEN local ELSE c
    /\ UNCHANGED <<claimed, ready, retired, database>>

Claim(c) ==
    /\ c \in started \ claimed
    /\ claimed' = claimed \cup {c}
    /\ database' = c
    /\ ready' = IF SerializeRegistration THEN ready ELSE ready \cup {c}
    /\ UNCHANGED <<started, retired, gate, local>>

Publish(c) ==
    /\ SerializeRegistration /\ gate = c /\ c \in claimed
    /\ local' = c
    /\ ready' = ready \cup {c}
    /\ gate' = NoSocket
    /\ UNCHANGED <<started, claimed, retired, database>>

Retire(c) ==
    /\ c \in ready \ retired
    /\ c # local
    /\ retired' = retired \cup {c}
    /\ database' = IF database = c THEN NoSocket ELSE database
    /\ UNCHANGED <<started, claimed, ready, gate, local>>

Next == \E c \in Sockets : Start(c) \/ Claim(c) \/ Publish(c) \/ Retire(c)
Spec == Init /\ [][Next]_vars

PublishedOwnsRoute == (gate = NoSocket /\ local \in ready) => database = local
====
