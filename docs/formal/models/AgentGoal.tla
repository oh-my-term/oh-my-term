---- MODULE AgentGoal ----
EXTENDS Naturals, FiniteSets

CONSTANT WholeRunOwnsTurn
RunIds == {1, 2}
Rounds == 2

VARIABLES phase, launched, owner, rounds, goalActive, stopRequested,
          overlap, ranWhilePaused

vars == <<phase, launched, owner, rounds, goalActive, stopRequested, overlap, ranWhilePaused>>

Init ==
    /\ phase = "idle"
    /\ launched = {}
    /\ owner = 0
    /\ rounds = 0
    /\ goalActive = TRUE
    /\ stopRequested = FALSE
    /\ overlap = FALSE
    /\ ranWhilePaused = FALSE

Start(id) ==
    /\ id \in RunIds \ launched
    /\ phase = "idle" \/ (~WholeRunOwnsTurn /\ phase = "saving")
    /\ overlap' = (overlap \/ phase # "idle")
    /\ phase' = "turn"
    /\ launched' = launched \cup {id}
    /\ owner' = id
    /\ stopRequested' = FALSE
    /\ UNCHANGED <<rounds, goalActive, ranWhilePaused>>

FinishTurn ==
    /\ phase = "turn"
    /\ IF goalActive /\ ~stopRequested /\ rounds < Rounds
          THEN /\ phase' = "saving"
               /\ rounds' = rounds + 1
               /\ owner' = owner
          ELSE /\ phase' = "idle"
               /\ owner' = 0
               /\ rounds' = rounds
    /\ UNCHANGED <<launched, goalActive, stopRequested, overlap, ranWhilePaused>>

Pause ==
    /\ goalActive
    /\ goalActive' = FALSE
    /\ UNCHANGED <<phase, launched, owner, rounds, stopRequested, overlap, ranWhilePaused>>

Stop ==
    /\ phase # "idle"
    /\ ~stopRequested
    /\ stopRequested' = TRUE
    /\ UNCHANGED <<phase, launched, owner, rounds, goalActive, overlap, ranWhilePaused>>

FinishSave ==
    /\ phase = "saving"
    /\ LET resume == ~stopRequested /\ (~WholeRunOwnsTurn \/ goalActive) IN
        /\ phase' = IF resume THEN "turn" ELSE "idle"
        /\ owner' = IF resume THEN owner ELSE 0
        /\ ranWhilePaused' = (ranWhilePaused \/ (resume /\ ~goalActive))
    /\ UNCHANGED <<launched, rounds, goalActive, stopRequested, overlap>>

Next == (\E id \in RunIds : Start(id)) \/ FinishTurn \/ Pause \/ Stop \/ FinishSave
Spec == Init /\ [][Next]_vars /\ WF_vars(FinishTurn) /\ WF_vars(FinishSave)
OneRunOwnsHarness == ~overlap
PausedGoalDoesNotContinue == ~ranWhilePaused
RunTerminates == (phase # "idle") ~> (phase = "idle")
====
