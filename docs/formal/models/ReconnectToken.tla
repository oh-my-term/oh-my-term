---- MODULE ReconnectToken ----
EXTENDS Naturals

CONSTANT CheckGeneration
VARIABLES active, generation, pending, lastDecision
vars == <<active, generation, pending, lastDecision>>

\* One session and two requests. Nonzero token generations model distinct
\* tokens. `key` abstracts the authenticated algorithm and public key together.
\* Signature validity is an input. Crypto, TTL timing and queue delivery are
\* outside this model. Close includes expiry.
Keys == {"ed25519", "p384"}
Slots == {1, 2}
Empty == [token |-> 0, key |-> "none"]

Init == /\ active = Empty
        /\ generation = 0
        /\ pending = [slot \in Slots |-> Empty]
        /\ lastDecision = [before |-> Empty, proof |-> Empty]

Auth(key) ==
    /\ generation < 3
    /\ active' = [token |-> generation + 1, key |-> key]
    /\ generation' = generation + 1
    /\ UNCHANGED <<pending, lastDecision>>

Verify(slot, key) ==
    /\ active # Empty
    /\ pending[slot] = Empty
    /\ key = active.key
    /\ pending' = [pending EXCEPT ![slot] = active]
    /\ UNCHANGED <<active, generation, lastDecision>>

Close ==
    /\ active # Empty
    /\ active' = Empty
    /\ UNCHANGED <<generation, pending, lastDecision>>

Finish(slot, revoked) ==
    /\ pending[slot] # Empty
    /\ generation < 3
    /\ pending' = [pending EXCEPT ![slot] = Empty]
    /\ IF active # Empty /\ (~CheckGeneration \/ active.token = pending[slot].token)
       THEN /\ lastDecision' = [before |-> active, proof |-> pending[slot]]
            /\ generation' = IF revoked THEN generation ELSE generation + 1
            /\ active' = IF revoked THEN Empty ELSE [token |-> generation + 1, key |-> active.key]
       ELSE UNCHANGED <<active, generation, lastDecision>>

Next == \/ \E key \in Keys : Auth(key)
        \/ \E slot \in Slots, key \in Keys : Verify(slot, key)
        \/ \E slot \in Slots, revoked \in BOOLEAN : Finish(slot, revoked)
        \/ Close

Spec == Init /\ [][Next]_vars
DecisionOwnsCurrentToken == lastDecision.proof = lastDecision.before
====
