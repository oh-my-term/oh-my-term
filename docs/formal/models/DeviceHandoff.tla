---- MODULE DeviceHandoff ----
CONSTANT SnapshotRoute
VARIABLES hinted, claimed, moved, phase, owner, fresh

Devices == {"a", "b"}
vars == <<hinted, claimed, moved, phase, owner, fresh>>

Init ==
    /\ hinted = {}
    /\ claimed = {}
    /\ moved = {}
    /\ phase = "route"
    /\ owner = "none"
    /\ fresh = FALSE

Hint(d) ==
    /\ d \notin hinted
    /\ hinted' = hinted \cup {d}
    /\ UNCHANGED <<claimed, moved, phase, owner, fresh>>

Claim(d) ==
    /\ d \in hinted \ claimed
    /\ claimed' = claimed \cup {d}
    /\ UNCHANGED <<hinted, moved, phase, owner, fresh>>

Move(d) ==
    /\ d \in claimed \ moved
    /\ moved' = moved \cup {d}
    /\ UNCHANGED <<hinted, claimed, phase, owner, fresh>>

ReadRoute ==
    /\ phase = "route"
    /\ owner' = IF "a" \in claimed THEN "new" ELSE "old"
    /\ fresh' = (SnapshotRoute /\ "a" \in claimed)
    /\ phase' = IF SnapshotRoute THEN "done" ELSE "freshness"
    /\ UNCHANGED <<hinted, claimed, moved>>

ReadFreshness ==
    /\ phase = "freshness"
    /\ fresh' = ("a" \in claimed)
    /\ phase' = "done"
    /\ UNCHANGED <<hinted, claimed, moved, owner>>

Next ==
    \/ \E d \in Devices : Hint(d) \/ Claim(d) \/ Move(d)
    \/ ReadRoute
    \/ ReadFreshness
    \/ /\ moved = Devices /\ phase = "done"
       /\ UNCHANGED vars

Spec == Init /\ [][Next]_vars
MoveOnlyAfterClaim == moved \subseteq claimed /\ claimed \subseteq hinted
ConsistentRoute == fresh => owner = "new"
====
