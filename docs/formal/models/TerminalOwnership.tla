---- MODULE TerminalOwnership ----
EXTENDS Naturals

CONSTANTS MaxEpoch, CheckCommitOwner
Epochs == 1..MaxEpoch
NoOwner == 0

VARIABLES epoch, conn, route, queued, lifecycle, p2p, badWrite, badTeardown

vars == <<epoch, conn, route, queued, lifecycle, p2p, badWrite, badTeardown>>

Init ==
    /\ epoch = 0
    /\ conn = NoOwner
    /\ route = NoOwner
    /\ queued = NoOwner
    /\ lifecycle = "running"
    /\ p2p = "relay"
    /\ badWrite = FALSE
    /\ badTeardown = FALSE

Claim ==
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ conn' = epoch'
    /\ route' = IF lifecycle = "running" THEN epoch' ELSE NoOwner
    /\ p2p' = "relay"
    /\ UNCHANGED <<queued, lifecycle, badWrite, badTeardown>>

Disconnect(sender) ==
    /\ sender = conn
    /\ conn' = NoOwner
    /\ route' = NoOwner
    /\ p2p' = "relay"
    /\ UNCHANGED <<epoch, queued, lifecycle, badWrite, badTeardown>>

\* A missing live-list entry contains no information about a PTY exit.
\* Both disconnect and omission leave the database lifecycle unchanged.
OmittedFromReconcile == UNCHANGED vars

ReceiveExit(sender) ==
    /\ sender = conn
    /\ lifecycle = "running"
    /\ queued = NoOwner
    /\ queued' = sender
    /\ UNCHANGED <<epoch, conn, route, lifecycle, p2p, badWrite, badTeardown>>

CommitExit ==
    /\ queued \in Epochs
    /\ LET current == queued = conn IN
        /\ lifecycle' = IF current \/ ~CheckCommitOwner THEN "exited" ELSE lifecycle
        /\ route' = IF current THEN NoOwner ELSE route
        /\ p2p' = IF current THEN "relay" ELSE p2p
        /\ badWrite' = (badWrite \/ (~current /\ ~CheckCommitOwner))
        /\ badTeardown' = (badTeardown \/ (~current /\ route' # route))
    /\ queued' = NoOwner
    /\ UNCHANGED <<epoch, conn>>

P2P(next) ==
    /\ lifecycle = "running"
    /\ route # NoOwner
    /\ <<p2p, next>> \in {<<"relay", "probing">>, <<"probing", "direct">>,
                            <<"probing", "relay">>, <<"direct", "relay">>}
    /\ p2p' = next
    /\ UNCHANGED <<epoch, conn, route, queued, lifecycle, badWrite, badTeardown>>

Next == Claim \/ CommitExit \/ OmittedFromReconcile
        \/ (\E sender \in Epochs : Disconnect(sender) \/ ReceiveExit(sender))
        \/ (\E next \in {"relay", "probing", "direct"} : P2P(next))

Spec == Init /\ [][Next]_vars
StaleStatusCannotEndSession == ~badWrite
StaleStatusCannotTearDownRoute == ~badTeardown
RoutedDirectHasLiveOwner == p2p = "direct" => (route = conn /\ conn # NoOwner /\ lifecycle = "running")
====
