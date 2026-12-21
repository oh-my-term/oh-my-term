---- MODULE DerpSubscription ----
CONSTANT DistinctMounts, WaitForExit
VARIABLES phase, dialing, writing, staleWrite
vars == <<phase, dialing, writing, staleWrite>>

\* One TXT source advertises /A and /a. /A is withdrawn and added again.
\* "old" and "new" name the two /A tasks, "other" is the /a task.
Init ==
    /\ phase = "empty" /\ dialing = {} /\ writing = {}
    /\ staleWrite = FALSE

Discover ==
    /\ phase = "empty" /\ phase' = "both"
    /\ dialing' = IF DistinctMounts THEN {"old", "other"} ELSE {"old"}
    /\ UNCHANGED <<writing, staleWrite>>

Handshake(task) ==
    /\ task \in dialing
    /\ dialing' = dialing \ {task}
    /\ writing' = writing \cup {task}
    /\ UNCHANGED <<phase, staleWrite>>

Withdraw ==
    /\ phase = "both" /\ phase' = "stopping"
    /\ UNCHANGED <<dialing, writing, staleWrite>>

\* Cancellation and actual completion are separate events. The join covers
\* both a pending HTTP upgrade and the writer of an established connection.
Exit ==
    /\ phase \in {"stopping", "removed", "readded"}
    /\ "old" \in dialing \cup writing
    /\ dialing' = dialing \ {"old"} /\ writing' = writing \ {"old"}
    /\ UNCHANGED <<phase, staleWrite>>

FinishRefresh ==
    /\ phase = "stopping"
    /\ ~WaitForExit \/ "old" \notin dialing \cup writing
    /\ phase' = "removed"
    /\ UNCHANGED <<dialing, writing, staleWrite>>

Readd ==
    /\ phase = "removed" /\ phase' = "readded"
    /\ dialing' = dialing \cup {"new"}
    /\ UNCHANGED <<writing, staleWrite>>

OldWrite ==
    /\ phase = "readded" /\ "old" \in writing
    /\ staleWrite' = TRUE
    /\ UNCHANGED <<phase, dialing, writing>>

Next == Discover \/ (\E task \in dialing : Handshake(task)) \/ Withdraw
        \/ Exit \/ FinishRefresh \/ Readd \/ OldWrite
Spec == Init /\ [][Next]_vars
OtherMountSurvives == phase # "empty" => "other" \in dialing \cup writing
NoStaleWrite == ~staleWrite
====
