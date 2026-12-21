----------------------- MODULE DirectViewerRecovery ------------------------
EXTENDS Naturals

CONSTANTS FenceTimer, CloseOnDecline, FenceLeaseCheck
VARIABLES status, owner, timer, leaseCheck, authCurrent, staleRevoke, declined

vars == <<status, owner, timer, leaseCheck, authCurrent, staleRevoke, declined>>

Init == /\ status = "live" /\ owner = 1 /\ timer = 0 /\ leaseCheck = 0
        /\ authCurrent = TRUE /\ staleRevoke = FALSE /\ declined = FALSE

LoseRelay == /\ status = "live" /\ timer = 0
             /\ status' = "grace" /\ timer' = owner
             /\ UNCHANGED <<owner, leaseCheck, authCurrent, staleRevoke, declined>>

Resume == /\ status = "grace" /\ authCurrent /\ ~declined /\ owner < 3
          /\ status' = "live" /\ owner' = owner + 1
          /\ UNCHANGED <<timer, leaseCheck, authCurrent, staleRevoke, declined>>

Decline == /\ status = "grace" /\ ~declined
           /\ declined' = TRUE
           /\ status' = IF CloseOnDecline THEN "revoked" ELSE status
           /\ UNCHANGED <<owner, timer, leaseCheck, authCurrent, staleRevoke>>

Logout == /\ authCurrent /\ authCurrent' = FALSE /\ status' = "revoked"
          /\ UNCHANGED <<owner, timer, leaseCheck, staleRevoke, declined>>

\* A store query captures the current suspended record, abstracted as owner.
\* Successful or transient results leave the suspension alone. A confirmed
\* denial may arrive even after that owner has resumed and been replaced.
StartLeaseCheck == /\ status = "grace" /\ leaseCheck = 0
                   /\ leaseCheck' = owner
                   /\ UNCHANGED <<status, owner, timer, authCurrent, staleRevoke, declined>>

FinishLeaseCheck == /\ leaseCheck # 0 /\ leaseCheck' = 0
                    /\ IF status = "grace" /\ leaseCheck = owner
                          THEN /\ authCurrent' = FALSE /\ status' = "revoked"
                               /\ UNCHANGED staleRevoke
                          ELSE /\ IF status = "grace" /\ ~FenceLeaseCheck
                                     THEN /\ status' = "revoked" /\ staleRevoke' = TRUE
                                     ELSE UNCHANGED <<status, staleRevoke>>
                               /\ UNCHANGED authCurrent
                    /\ UNCHANGED <<owner, timer, declined>>

Expire == /\ timer # 0 /\ timer' = 0
          /\ IF status = "grace" /\ timer = owner
                THEN /\ status' = "revoked" /\ UNCHANGED staleRevoke
                ELSE /\ status' = IF FenceTimer THEN status ELSE "revoked"
                     /\ staleRevoke' = (staleRevoke \/ (~FenceTimer /\ status = "live"))
          /\ UNCHANGED <<owner, leaseCheck, authCurrent, declined>>

Next == LoseRelay \/ Resume \/ Decline \/ Logout \/ Expire \/ StartLeaseCheck \/ FinishLeaseCheck
Spec == Init /\ [][Next]_vars
RevocationClosesGrace == ~authCurrent => status = "revoked"
OldCallbackCannotRevokeNewOwner == ~staleRevoke
RejectedObserverRevokesLease == declined => status = "revoked"
=============================================================================
