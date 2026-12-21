---- MODULE TerminalIdentity ----
EXTENDS Naturals

CONSTANT WaitForConfirmation
VARIABLES pending, generation, authorized, delivered, accepted
vars == <<pending, generation, authorized, delivered, accepted>>

\* One session, two possible connection keys, up to two session generations.
\* A verified signature is abstracted as the matching key and transcript.
\* `authorized` also abstracts the current password credential for this offer.
\* Timeout represents the bounded pending offer expiring or session cleanup.
Keys == {"ed25519", "p384"}
Empty == [key |-> "none", gen |-> 0, attempt |-> 0]

Init == /\ pending = Empty
        /\ generation = 0
        /\ authorized = Keys
        /\ delivered = Empty
        /\ accepted = Empty

Offer(key, attempt) ==
    /\ pending = Empty
    /\ key \in authorized
    /\ pending' = [key |-> key, gen |-> generation, attempt |-> attempt]
    /\ delivered' = IF WaitForConfirmation THEN delivered ELSE pending'
    /\ UNCHANGED <<generation, authorized, accepted>>

Confirm(key, attempt) ==
    /\ pending # Empty
    /\ pending.key = key
    /\ pending.attempt = attempt
    /\ generation = pending.gen
    /\ key \in authorized
    /\ delivered' = pending
    /\ accepted' = pending
    /\ pending' = Empty
    /\ UNCHANGED <<generation, authorized>>

ChangeAuthority(key) ==
    /\ authorized' = IF key \in authorized THEN authorized \ {key} ELSE authorized \union {key}
    /\ UNCHANGED <<pending, generation, delivered, accepted>>

ReplaceConnection ==
    /\ generation < 2
    /\ generation' = generation + 1
    /\ UNCHANGED <<pending, authorized, delivered, accepted>>

Timeout == /\ pending # Empty
           /\ pending' = Empty
           /\ UNCHANGED <<generation, authorized, delivered, accepted>>

Next == \/ \E key \in Keys, attempt \in 1..2 : Offer(key, attempt) \/ Confirm(key, attempt)
        \/ \E key \in Keys : ChangeAuthority(key)
        \/ ReplaceConnection
        \/ Timeout

Spec == Init /\ [][Next]_vars
DeliveryRequiresConfirmation == delivered = accepted
====
