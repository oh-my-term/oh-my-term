---- MODULE DeviceViewer ----
EXTENDS Naturals

CONSTANT RequireViewerScope
VARIABLES epoch, active, keys, invalidDispatch
vars == <<epoch, active, keys, invalidDispatch>>

\* Two dedicated viewer sockets, at most two replacements each. A proof or
\* frame carries the socket epoch it was received on. Valid encryption is
\* abstracted by the frame's reference to a confirmed key for its scope.
Links == 1..2
Scopes == {"device", "pty"}
Commands == {"list", "input", "kill", "handoff"}

Init == /\ epoch = [link \in Links |-> 0]
        /\ active = {}
        /\ keys = [link \in Links |-> {}]
        /\ invalidDispatch = FALSE

Open(link) ==
    /\ link \notin active
    /\ epoch[link] < 2
    /\ epoch' = [epoch EXCEPT ![link] = @ + 1]
    /\ active' = active \union {link}
    /\ keys' = [keys EXCEPT ![link] = {}]
    /\ UNCHANGED invalidDispatch

Close(link) ==
    /\ link \in active
    /\ active' = active \ {link}
    /\ keys' = [keys EXCEPT ![link] = {}]
    /\ UNCHANGED <<epoch, invalidDispatch>>

Confirm(link, stamp, scope) ==
    /\ link \in active
    /\ stamp = epoch[link]
    /\ scope \notin keys[link]
    /\ keys' = [keys EXCEPT ![link] = @ \union {scope}]
    /\ UNCHANGED <<epoch, active, invalidDispatch>>

ViewerMayDispatch(link, stamp, scope, encrypted, cmd) ==
    /\ stamp = epoch[link]
    /\ encrypted
    /\ scope \in keys[link]
    /\ IF scope = "device" THEN cmd = "list" ELSE cmd \in {"input", "kill"}

Dispatch(link, stamp, scope, encrypted, cmd) ==
    /\ link \in active
    /\ ( ViewerMayDispatch(link, stamp, scope, encrypted, cmd)
         \/ (~RequireViewerScope /\ ~encrypted /\ cmd = "kill") )
    /\ invalidDispatch' = (invalidDispatch \/ ~ViewerMayDispatch(link, stamp, scope, encrypted, cmd))
    /\ UNCHANGED <<epoch, active, keys>>

Next == \E link \in Links :
           Open(link) \/ Close(link)
           \/ \E stamp \in 1..2, scope \in Scopes : Confirm(link, stamp, scope)
           \/ \E frameEpoch \in 1..2, frameScope \in Scopes, encrypted \in BOOLEAN, cmd \in Commands :
                  Dispatch(link, frameEpoch, frameScope, encrypted, cmd)

Spec == Init /\ [][Next]_vars
OnlyConfirmedViewerDispatches == ~invalidDispatch
====
