---- MODULE WorkspaceProfileLogin ----
EXTENDS Naturals
VARIABLES generation, pending, authorized, committed, cancelled, sender, reader
vars == <<generation, pending, authorized, committed, cancelled, sender, reader>>

Init ==
    /\ generation = 0
    /\ pending = 0
    /\ authorized = {}
    /\ committed = {}
    /\ cancelled = {}
    /\ sender = TRUE
    /\ reader = TRUE

Begin ==
    /\ generation < 3 /\ pending = 0
    /\ generation' = generation + 1
    /\ pending' = generation'
    /\ UNCHANGED <<authorized, committed, cancelled, sender, reader>>

Verify(g) ==
    /\ g = pending
    /\ authorized' = authorized \cup {g}
    /\ UNCHANGED <<generation, pending, committed, cancelled, sender, reader>>

Cancel ==
    /\ pending # 0
    /\ pending' = 0
    /\ cancelled' = cancelled \cup {pending}
    /\ UNCHANGED <<generation, authorized, committed, sender, reader>>

Commit ==
    /\ pending \in authorized
    /\ committed' = committed \cup {pending}
    /\ pending' = 0
    /\ UNCHANGED <<generation, authorized, cancelled, sender, reader>>

Disconnect ==
    /\ sender
    /\ sender' = FALSE /\ reader' = FALSE
    /\ UNCHANGED <<generation, pending, authorized, committed, cancelled>>

Next == Begin \/ (\E g \in 1..3 : Verify(g)) \/ Cancel \/ Commit \/ Disconnect
Spec == Init /\ [][Next]_vars

VisibleOnlyAfterLogin == committed \subseteq authorized
CancelledNeverVisible == cancelled \cap committed = {}
NoDetachedHolderReader == sender = reader
====
