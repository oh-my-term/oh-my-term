---- MODULE SplitLayout ----
EXTENDS Naturals, FiniteSets

CONSTANTS MaxColumns, MaxRows, PaneCount
Panes == 1..PaneCount
Hidden == {}
Grid(c, r) == (1..c) \X (1..r)
Rectangle == {Grid(w, h) : w \in 1..MaxColumns, h \in 1..MaxRows}

VARIABLES columns, rows, placement, minimized
vars == <<columns, rows, placement, minimized>>
Visible == {p \in Panes : placement[p] # Hidden}

Init ==
    /\ columns = MaxColumns
    /\ rows = MaxRows
    /\ placement = [p \in Panes |-> Hidden]
    /\ minimized = {}

MoveShape(shape, x, y) == {<<point[1] + x - 1, point[2] + y - 1>> : point \in shape}
Fits(p, cells) ==
    /\ cells \subseteq Grid(columns, rows)
    /\ \A other \in Visible \ {p} : cells \cap placement[other] = {}

Place(p, cells) ==
    /\ Fits(p, cells)
    /\ placement' = [placement EXCEPT ![p] = cells]
    /\ minimized' = minimized \ {p}
    /\ UNCHANGED <<columns, rows>>

Minimize(p) ==
    /\ p \in Visible
    /\ placement' = [placement EXCEPT ![p] = Hidden]
    /\ minimized' = minimized \cup {p}
    /\ UNCHANGED <<columns, rows>>

RestoreReplacing(p, cells) ==
    /\ p \in minimized
    /\ cells \subseteq Grid(columns, rows)
    /\ LET overlap == {q \in Visible : placement[q] \cap cells # {}} IN
        /\ placement' = [q \in Panes |->
             IF q = p THEN cells ELSE IF q \in overlap THEN Hidden ELSE placement[q]]
        /\ minimized' = (minimized \ {p}) \cup overlap
    /\ UNCHANGED <<columns, rows>>

Detach(p) ==
    /\ p \in Visible \cup minimized
    /\ placement' = [placement EXCEPT ![p] = Hidden]
    /\ minimized' = minimized \ {p}
    /\ UNCHANGED <<columns, rows>>

Grow(c, r) ==
    /\ c >= columns /\ r >= rows
    /\ columns' = c
    /\ rows' = r
    /\ UNCHANGED <<placement, minimized>>

\* Abstract the user-visible sort order as pane rank. The property is
\* independent of rank and the JS implementation supplies the actual order.
Rank(p) == Cardinality({q \in Visible : q < p})
Shrink(c, r) ==
    /\ c <= columns /\ r <= rows /\ (c < columns \/ r < rows)
    /\ columns' = c
    /\ rows' = r
    /\ placement' = [p \in Panes |-> IF p \in Visible /\ Rank(p) < c * r
        THEN {<<(Rank(p) \div r) + 1, (Rank(p) % r) + 1>>} ELSE Hidden]
    /\ minimized' = minimized \cup {p \in Visible : Rank(p) >= c * r}

Next ==
    \/ \E c \in 1..MaxColumns, r \in 1..MaxRows : Grow(c, r) \/ Shrink(c, r)
    \/ \E p \in Panes :
        \/ Minimize(p) \/ Detach(p)
        \/ \E shape \in Rectangle, x \in 1..columns, y \in 1..rows :
            LET cells == MoveShape(shape, x, y) IN Place(p, cells) \/ RestoreReplacing(p, cells)

Spec == Init /\ [][Next]_vars
WithinBounds == \A p \in Visible : placement[p] \subseteq Grid(columns, rows)
NoOverlap == \A p,q \in Visible : p # q => placement[p] \cap placement[q] = {}
MinimizedIsHidden == minimized \cap Visible = {}
====
