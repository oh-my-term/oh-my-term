---- MODULE FilesCreate ----
EXTENDS Naturals

CONSTANT GuardFolder
VARIABLES generation, sentAt, promptAt, phase, kind, wrongTarget, replacedView

vars == <<generation, sentAt, promptAt, phase, kind, wrongTarget, replacedView>>

Init ==
    /\ generation = 0
    /\ sentAt = 0
    /\ promptAt = 0
    /\ phase = "idle"
    /\ kind = "folder"
    /\ wrongTarget = FALSE
    /\ replacedView = FALSE

Open(k) ==
    /\ phase = "idle"
    /\ phase' = "prompt"
    /\ kind' = k
    /\ promptAt' = generation
    /\ UNCHANGED <<generation, sentAt, wrongTarget, replacedView>>

Navigate ==
    /\ generation < 3
    /\ generation' = generation + 1
    /\ UNCHANGED <<sentAt, promptAt, phase, kind, wrongTarget, replacedView>>

Guarded == kind = "file" \/ GuardFolder

Confirm ==
    /\ phase = "prompt"
    /\ LET maySend == ~Guarded \/ generation = promptAt IN
        /\ phase' = IF maySend THEN "in-flight" ELSE "idle"
        /\ wrongTarget' = (wrongTarget \/ (maySend /\ generation # promptAt))
    /\ sentAt' = generation
    /\ UNCHANGED <<generation, promptAt, kind, replacedView>>

Cancel ==
    /\ phase = "prompt"
    /\ phase' = "idle"
    /\ UNCHANGED <<generation, sentAt, promptAt, kind, wrongTarget, replacedView>>

Reply ==
    /\ phase = "in-flight"
    /\ phase' = "idle"
    /\ replacedView' = (replacedView \/ (~Guarded /\ generation # sentAt))
    /\ UNCHANGED <<generation, sentAt, promptAt, kind, wrongTarget>>

Next == Navigate \/ Confirm \/ Cancel \/ Reply \/ (\E k \in {"file", "folder"} : Open(k))
Spec == Init /\ [][Next]_vars
TargetStaysBound == ~wrongTarget
ReplyDoesNotReplaceNewView == ~replacedView
====
