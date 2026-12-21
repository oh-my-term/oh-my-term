-------------------------- MODULE E2eReceive -------------------------------
EXTENDS Naturals

CONSTANTS KeyScoped, GuardOwner
VARIABLES socket, owner, channel, key, seen, globalSeen,
          pending, rejectedFresh, committedStale, replayed

vars == <<socket, owner, channel, key, seen, globalSeen,
          pending, rejectedFresh, committedStale, replayed>>
Empty == [path |-> "ws", transport |-> 0, key |-> 0, seq |-> 0]

Init == /\ socket = 1 /\ owner = 1 /\ channel = 1 /\ key = 1
        /\ seen = [k \in 1..2 |-> 0] /\ globalSeen = 0
        /\ pending = Empty /\ rejectedFresh = FALSE
        /\ committedStale = FALSE /\ replayed = FALSE

ReplaceSocket ==
    /\ socket < 3
    /\ socket' = socket + 1
    /\ UNCHANGED <<owner, channel, key, seen, globalSeen, pending,
                   rejectedFresh, committedStale, replayed>>

ResumeKey ==
    /\ owner # socket
    /\ owner' = socket
    /\ UNCHANGED <<socket, channel, key, seen, globalSeen, pending,
                   rejectedFresh, committedStale, replayed>>

InstallKey ==
    /\ key = 1
    /\ key' = 2
    /\ owner' = socket
    /\ channel' = 0
    /\ UNCHANGED <<socket, seen, globalSeen, pending, rejectedFresh,
                   committedStale, replayed>>

ReplaceChannel ==
    /\ channel < 2
    /\ channel' = channel + 1
    /\ UNCHANGED <<socket, owner, key, seen, globalSeen, pending,
                   rejectedFresh, committedStale, replayed>>

CurrentTransport(path) == IF path = "ws" THEN socket ELSE channel
Live(frame) ==
    /\ frame.key = key
    /\ frame.transport = CurrentTransport(frame.path)
    /\ IF frame.path = "ws" THEN owner = socket ELSE channel # 0

Receive(path, seq) ==
    /\ pending = Empty
    /\ LET frame == [path |-> path, transport |-> CurrentTransport(path),
                     key |-> key, seq |-> seq]
           watermark == IF KeyScoped THEN seen[key] ELSE globalSeen
       IN /\ Live(frame)
          /\ IF seq > watermark
                THEN /\ pending' = frame /\ UNCHANGED rejectedFresh
                ELSE /\ pending' = Empty
                     /\ rejectedFresh' = (rejectedFresh \/ seq > seen[key])
    /\ UNCHANGED <<socket, owner, channel, key, seen, globalSeen, committedStale, replayed>>

DecryptCompletes ==
    /\ pending # Empty
    /\ pending' = Empty
    /\ IF Live(pending) \/ ~GuardOwner
          THEN /\ seen' = [seen EXCEPT ![pending.key] = pending.seq]
               /\ globalSeen' = pending.seq
               /\ committedStale' = (committedStale \/ ~Live(pending))
               /\ replayed' = (replayed \/ pending.seq <= seen[pending.key])
          ELSE UNCHANGED <<seen, globalSeen, committedStale, replayed>>
    /\ UNCHANGED <<socket, owner, channel, key, rejectedFresh>>

Next == ReplaceSocket \/ ResumeKey \/ InstallKey \/ ReplaceChannel \/ DecryptCompletes
        \/ \E path \in {"ws", "p2p"}, seq \in 1..3 : Receive(path, seq)

Spec == Init /\ [][Next]_vars
FreshKeyHasOwnWatermark == ~rejectedFresh
OnlyCurrentOwnerCommits == ~committedStale
SameKeyRejectsReplay == ~replayed
=============================================================================
