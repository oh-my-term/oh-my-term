---- MODULE SessionDirectory ----
EXTENDS Naturals

CONSTANTS CheckRequest, ApplyPath, RequireListing
VARIABLES generation, requests, panel, shown, cwd, submitted, stale, wrong
vars == <<generation, requests, panel, shown, cwd, submitted, stale, wrong>>

Init ==
    /\ generation = 0 /\ requests = {}
    /\ panel = "settings" /\ shown = 0 /\ cwd = 0
    /\ submitted = FALSE /\ stale = FALSE /\ wrong = FALSE

Browse ==
    /\ generation < 3 /\ ~submitted
    /\ generation' = generation + 1
    /\ requests' = requests \cup {generation'}
    /\ panel' = "loading" /\ shown' = generation'
    /\ UNCHANGED <<cwd, submitted, stale, wrong>>

Reply(id, ok) ==
    /\ id \in requests
    /\ requests' = requests \ {id}
    /\ LET current == panel = "loading" /\ generation = id IN
        IF CheckRequest /\ ~current THEN
            UNCHANGED <<panel, shown, cwd, stale>>
        ELSE
            /\ stale' = (stale \/ ~current)
            /\ panel' = IF ok THEN "loaded" ELSE "error"
            /\ shown' = id
            /\ cwd' = IF ok /\ ApplyPath THEN id ELSE cwd
    /\ UNCHANGED <<generation, submitted, wrong>>

Return(undo) ==
    /\ panel # "settings" /\ ~submitted
    /\ panel' = "settings"
    /\ cwd' = IF undo THEN 0 ELSE cwd
    /\ shown' = cwd'
    /\ UNCHANGED <<generation, requests, submitted, stale, wrong>>

Create ==
    /\ ~submitted /\ (~RequireListing \/ panel \in {"settings", "loaded"})
    /\ submitted' = TRUE
    /\ wrong' = (panel \in {"loading", "error"} \/ cwd # shown)
    /\ UNCHANGED <<generation, requests, panel, shown, cwd, stale>>

Next == Browse \/ Create \/ (\E undo \in BOOLEAN : Return(undo))
        \/ (\E id \in requests, ok \in BOOLEAN : Reply(id, ok))
Spec == Init /\ [][Next]_vars
CurrentRequest == ~stale
VisibleDirectory == ~wrong
====
