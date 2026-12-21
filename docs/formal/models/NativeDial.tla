---- MODULE NativeDial ----
EXTENDS Naturals
CONSTANTS CancelObservers, ParallelPrepare, WaitForSetup, InterruptWrites, BypassSlowTxt
VARIABLES direct, relay, socket, observers, opens, setup, transport, upgrades, discovery, writer
connection == <<direct, relay, socket, observers, opens, setup, transport, upgrades, discovery>>
vars == <<connection, writer>>
connecting == {"discovery", "pending", "upgrade"}
freshDiscovery == [txt |-> "pending", graceExpired |-> FALSE, chosen |-> "none"]
releasedDiscovery == [txt |-> "released", graceExpired |-> FALSE, chosen |-> "none"]

Init ==
    /\ direct \in {"pending", "absent"}
    /\ relay = IF direct = "absent" THEN "discovery" ELSE "waiting"
    /\ socket = "connecting" /\ observers = FALSE /\ opens = 0
    /\ setup = "none" /\ transport = "none" /\ upgrades = 0 /\ writer = "idle"
    /\ discovery = freshDiscovery

StartRelay ==
    /\ socket = "connecting" /\ relay = "waiting"
    /\ relay' = "discovery"
    /\ UNCHANGED <<direct, socket, observers, opens, setup, transport, upgrades, discovery>>

\* Two sources at the initial choice: first a TXT lookup, then an already
\* configured relay. The runtime may keep resolving after launching a dial.
FinishTxt ==
    /\ relay = "discovery" /\ discovery.txt = "pending"
    /\ \E answer \in {"ready", "empty"}:
        discovery' = [discovery EXCEPT !.txt = answer]
    /\ UNCHANGED <<direct, relay, socket, observers, opens, setup, transport, upgrades>>

ExpireDiscoveryGrace ==
    /\ relay = "discovery" /\ ~discovery.graceExpired
    /\ discovery' = [discovery EXCEPT !.graceExpired = TRUE]
    /\ UNCHANGED <<direct, relay, socket, observers, opens, setup, transport, upgrades>>

ChooseNode ==
    /\ relay = "discovery"
    /\ discovery.txt # "pending" \/ (BypassSlowTxt /\ discovery.graceExpired)
    /\ discovery' = [discovery EXCEPT !.chosen = IF discovery.txt = "ready" THEN "txt" ELSE "fixed"]
    /\ relay' = "pending" /\ setup' = "running"
    /\ transport' = IF ParallelPrepare THEN "dialing" ELSE "waiting"
    /\ UNCHANGED <<direct, socket, observers, opens, upgrades>>

Prepare ==
    /\ relay = "pending" /\ transport = "dialing"
    /\ transport' = "ready"
    /\ UNCHANGED <<direct, relay, socket, observers, opens, setup, upgrades, discovery>>

IdleTimeout ==
    /\ relay = "pending" /\ setup = "running" /\ transport = "ready"
    /\ transport' = "expired"
    /\ UNCHANGED <<direct, relay, socket, observers, opens, setup, upgrades, discovery>>

FinishSetup ==
    /\ relay = "pending" /\ setup = "running"
    /\ setup' = "done"
    /\ transport' = IF transport \in {"waiting", "expired"} THEN "dialing" ELSE transport
    /\ UNCHANGED <<direct, relay, socket, observers, opens, upgrades, discovery>>

SendUpgrade ==
    /\ relay = "pending" /\ transport = "ready"
    /\ WaitForSetup => setup = "done"
    /\ relay' = "upgrade" /\ upgrades' = upgrades + 1
    /\ UNCHANGED <<direct, socket, observers, opens, setup, transport, discovery>>

FailDirect ==
    /\ socket = "connecting" /\ direct = "pending"
    /\ direct' = "failed" /\ relay' = IF relay = "waiting" THEN "discovery" ELSE relay
    /\ socket' = IF relay = "failed" THEN "closed" ELSE socket
    /\ UNCHANGED <<observers, opens, setup, transport, upgrades, discovery>>

ReleaseAttempt ==
    /\ setup' = "none" /\ transport' = "none" /\ upgrades' = upgrades
    /\ discovery' = releasedDiscovery

FailRelay ==
    /\ socket = "connecting" /\ relay \in connecting
    /\ relay' = "failed"
    /\ socket' = IF direct = "pending" THEN socket ELSE "closed"
    /\ ReleaseAttempt
    /\ UNCHANGED <<direct, observers, opens>>

Win(path) ==
    /\ socket = "connecting"
    /\ IF path = "direct" THEN direct = "pending" ELSE relay = "upgrade"
    /\ socket' = path /\ opens' = opens + 1
    /\ observers' = (path = "relay")
    /\ direct' = "done" /\ relay' = "done"
    /\ ReleaseAttempt

Close ==
    /\ socket # "closed"
    /\ socket' = "closed" /\ direct' = "done" /\ relay' = "done"
    /\ observers' = IF CancelObservers THEN FALSE ELSE observers
    /\ ReleaseAttempt
    /\ UNCHANGED opens
    /\ writer' = "idle"

\* One pending write and a second frame already queued. Revoke is observed
\* when the task is polled. It cannot recall bytes already in the OS buffer.
BlockWrite ==
    /\ socket \in {"direct", "relay"} /\ writer = "idle"
    /\ writer' = "blocked" /\ UNCHANGED connection

QueueClose ==
    /\ writer = "blocked"
    /\ writer' = "closing" /\ UNCHANGED connection

Revoke ==
    /\ writer \in {"blocked", "closing"}
    /\ IF InterruptWrites THEN Close
       ELSE writer' = "revoked" /\ UNCHANGED connection

Resume ==
    /\ writer \in {"blocked", "closing", "revoked"}
    /\ writer' = IF writer = "revoked" THEN "late" ELSE "drained"
    /\ UNCHANGED connection

Dial == StartRelay \/ FinishTxt \/ ExpireDiscoveryGrace \/ ChooseNode \/ Prepare
        \/ IdleTimeout \/ FinishSetup \/ SendUpgrade
        \/ FailDirect \/ FailRelay \/ Win("direct") \/ Win("relay")
Next == (Dial /\ UNCHANGED writer) \/ Close \/ BlockWrite \/ QueueClose \/ Revoke \/ Resume
Spec == Init /\ [][Next]_vars
OneWinner == opens <= 1
ObserversHaveOwner == observers => socket = "relay"
NoStalledFallback == socket = "connecting" => (direct = "pending" \/ relay \in connecting)
PrepareDuringSetup == setup = "running" => transport # "waiting"
SetupBeforeUpgrade == relay = "upgrade" => setup = "done"
OneUpgrade == upgrades <= 1
NoOrphanAttempt == relay \notin {"pending", "upgrade"} => (setup = "none" /\ transport = "none")
NoWriteAfterRevoke == writer # "late"
ReadyRelayCanStart == (relay = "discovery" /\ discovery.graceExpired) => ENABLED ChooseNode
ChooseEarlierReady == (relay \in {"pending", "upgrade"} /\ discovery.txt = "ready") => discovery.chosen = "txt"
ReleaseDiscovery == relay \in {"failed", "done"} => discovery = releasedDiscovery
====
