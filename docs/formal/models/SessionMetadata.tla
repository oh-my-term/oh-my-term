---- MODULE SessionMetadata ----
EXTENDS Naturals, Integers

CONSTANTS PreserveAcknowledged, RestartSettledUndo, CreateFromDisplayedGroup

Fields == {"pending", "group"}
None == -1
Empty == [field \in Fields |-> None]
NoCommand == [number |-> 0, value |-> 0]
NoCommands == [field \in Fields |-> NoCommand]
NoUndo == [field |-> "", previous |-> 0, expected |-> 0]
Idle == [field \in Fields |-> FALSE]

VARIABLES generation, present, server, base, wanted, sent, owner, snapshot, snapshotOwner,
          acknowledged, writes, lostAcknowledgement, ready, undo, createdWithStaleGroup

vars == <<generation, present, server, base, wanted, sent, owner, snapshot, snapshotOwner,
          acknowledged, writes, lostAcknowledgement, ready, undo>>
allVars == <<vars, createdWithStaleGroup>>

Values == [field \in Fields |-> 0]

Init ==
    /\ generation = 0
    /\ present = TRUE
    /\ server = Values
    /\ base = Values
    /\ wanted = NoCommands
    /\ sent = NoCommands
    /\ owner = Empty
    /\ snapshot = Empty
    /\ snapshotOwner = None
    /\ acknowledged = Empty
    /\ writes = 0
    /\ lostAcknowledgement = FALSE
    /\ ready = Idle
    /\ undo = NoUndo
    /\ createdWithStaleGroup = FALSE

Showing(field) == IF wanted[field] # NoCommand THEN wanted[field].value ELSE base[field]

Choose(field, value) ==
    /\ present /\ writes < 3 /\ value # Showing(field)
    /\ wanted' = [wanted EXCEPT ![field] = [number |-> writes + 1, value |-> value]]
    /\ writes' = writes + 1
    /\ ready' = [ready EXCEPT ![field] = TRUE]
    /\ undo' = [field |-> field, previous |-> Showing(field), expected |-> value]
    /\ UNCHANGED <<generation, present, server, base, sent, owner, snapshot,
                   snapshotOwner, acknowledged, lostAcknowledgement>>

Undo ==
    /\ present /\ undo # NoUndo /\ writes < 3
    /\ LET field == undo.field IN
        /\ Showing(field) = undo.expected
        /\ wanted' = [wanted EXCEPT ![field] = [number |-> writes + 1, value |-> undo.previous]]
        /\ ready' = [ready EXCEPT ![field] = (RestartSettledUndo \/ wanted[field] # NoCommand)]
    /\ writes' = writes + 1
    /\ undo' = NoUndo
    /\ UNCHANGED <<generation, present, server, base, sent, owner, snapshot,
                   snapshotOwner, acknowledged, lostAcknowledgement>>

Send(field) ==
    /\ present /\ wanted[field] # NoCommand /\ sent[field] = NoCommand /\ ready[field]
    /\ sent' = [sent EXCEPT ![field] = wanted[field]]
    /\ owner' = [owner EXCEPT ![field] = generation]
    /\ UNCHANGED <<generation, present, server, base, wanted, snapshot, snapshotOwner,
                   acknowledged, writes, lostAcknowledgement, ready, undo>>

Reply(field, success) ==
    /\ sent[field] # NoCommand
    /\ LET applies == present /\ owner[field] = generation
           commits == applies /\ success
           settled == applies /\ wanted[field] = sent[field]
       IN
          /\ server' = IF commits THEN [server EXCEPT ![field] = sent[field].value] ELSE server
          /\ base' = IF commits THEN [base EXCEPT ![field] = sent[field].value] ELSE base
          /\ wanted' = IF settled THEN [wanted EXCEPT ![field] = NoCommand] ELSE wanted
          /\ acknowledged' =
                IF commits /\ snapshotOwner = generation
                  THEN [acknowledged EXCEPT ![field] = sent[field].value] ELSE acknowledged
          /\ ready' = IF settled THEN [ready EXCEPT ![field] = FALSE] ELSE ready
          /\ undo' = IF settled /\ ~success /\ undo.field = field THEN NoUndo ELSE undo
    /\ sent' = [sent EXCEPT ![field] = NoCommand]
    /\ owner' = [owner EXCEPT ![field] = None]
    /\ UNCHANGED <<generation, present, snapshot, snapshotOwner, writes, lostAcknowledgement>>

Read ==
    /\ present /\ snapshotOwner = None
    /\ snapshot' = server
    /\ snapshotOwner' = generation
    /\ acknowledged' = Empty
    /\ UNCHANGED <<generation, present, server, base, wanted, sent, owner, writes, lostAcknowledgement, ready, undo>>

Receive ==
    /\ snapshotOwner # None
    /\ LET applies == present /\ snapshotOwner = generation
           resolved(field) ==
               IF PreserveAcknowledged /\ acknowledged[field] # None
                 THEN acknowledged[field] ELSE snapshot[field]
       IN
          /\ base' = IF applies THEN [field \in Fields |-> resolved(field)] ELSE base
          /\ lostAcknowledgement' = (lostAcknowledgement \/ (applies /\
                 \E field \in Fields : acknowledged[field] # None /\ resolved(field) # acknowledged[field]))
    /\ snapshot' = Empty
    /\ snapshotOwner' = None
    /\ acknowledged' = Empty
    /\ UNCHANGED <<generation, present, server, wanted, sent, owner, writes, ready, undo>>

Switch ==
    /\ generation = 0
    /\ generation' = 1
    /\ present' = TRUE
    /\ server' = Values
    /\ base' = Values
    /\ wanted' = NoCommands
    /\ ready' = Idle
    /\ undo' = NoUndo
    /\ UNCHANGED <<sent, owner, snapshot, snapshotOwner, acknowledged, writes, lostAcknowledgement>>

Delete ==
    /\ present
    /\ present' = FALSE
    /\ wanted' = NoCommands
    /\ ready' = Idle
    /\ undo' = NoUndo
    /\ UNCHANGED <<generation, server, base, sent, owner, snapshot,
                   snapshotOwner, acknowledged, writes, lostAcknowledgement>>

Done ==
    /\ ~present /\ generation = 1 /\ sent = NoCommands /\ snapshotOwner = None
    /\ UNCHANGED vars

MetadataNext ==
    \/ Read \/ Receive \/ Switch \/ Delete \/ Undo \/ Done
    \/ \E field \in Fields :
       \/ Send(field)
       \/ \E value \in 0..1 : Choose(field, value)
       \/ \E success \in BOOLEAN : Reply(field, success)

QuickCreate ==
    /\ present
    /\ LET group == IF CreateFromDisplayedGroup THEN Showing("group") ELSE base["group"]
       IN createdWithStaleGroup' = (createdWithStaleGroup \/ group # Showing("group"))
    /\ UNCHANGED vars

Next == QuickCreate \/ (MetadataNext /\ UNCHANGED createdWithStaleGroup)

Spec == Init /\ [][Next]_allVars
AcknowledgedPatchSurvives == ~lostAcknowledgement
DeletedRowHasNoQueuedWrite == present \/ wanted = NoCommands
QueuedCommandCanStart == \A field \in Fields : wanted[field] # NoCommand => ready[field]
QuickCreateUsesDisplayedGroup == ~createdWithStaleGroup
====
