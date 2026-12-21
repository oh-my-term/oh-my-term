-------------------------- MODULE NetworkRecovery --------------------------
EXTENDS Naturals

CONSTANT FenceSocket
VARIABLES socket, parked, load, poll, staleApplied

vars == <<socket, parked, load, poll, staleApplied>>

Init == /\ socket = 1 /\ parked = FALSE /\ load = TRUE
        /\ poll = 0 /\ staleApplied = FALSE

Offline == /\ ~parked /\ parked' = TRUE /\ load' = FALSE
           /\ UNCHANGED <<socket, poll, staleApplied>>

Query == /\ parked /\ poll = 0 /\ poll' = socket
         /\ UNCHANGED <<socket, parked, load, staleApplied>>

Replace == /\ socket < 3 /\ socket' = socket + 1
           /\ parked' = FALSE /\ load' = TRUE
           /\ UNCHANGED <<poll, staleApplied>>

Reply == /\ poll # 0 /\ poll' = 0
         /\ IF poll = socket /\ parked
              THEN /\ parked' = FALSE /\ load' = TRUE /\ UNCHANGED staleApplied
              ELSE /\ staleApplied' = (staleApplied \/ (~FenceSocket /\ poll # socket))
                   /\ UNCHANGED <<parked, load>>
         /\ UNCHANGED socket

Next == Offline \/ Query \/ Replace \/ Reply
Spec == Init /\ [][Next]_vars
NoStaleResume == ~staleApplied
NoAttachTimeoutWhileParked == parked => ~load
=============================================================================
