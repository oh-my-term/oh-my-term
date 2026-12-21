---- MODULE AcpPromptDelivery ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS CheckAtCommit, SerialQueue, KeepPreempted, RequireExplicitResend, DiscardPartial
VARIABLE delivery

(* acp.rs: SessionState, commit_queue_mutation, arm_prompt_dispatch,
   send_claimed_prompt and promote_queued_prompt. One session, two queue IDs,
   one crash, independently changing current-generation model and permission.
   A prefix lacks the outer closing brace, so even an EOF-delimited parser
   cannot submit it. A complete JSON object may escape before its newline. *)
Items == {"a", "b"}
Idle == [item |-> "none", phase |-> "idle"]
Empty == <<>>
AsSet(queue) == {queue[i] : i \in DOMAIN queue}
First(queue) == IF Len(queue) = 0 THEN "none" ELSE Head(queue)
Without(queue, item) == SelectSeq(queue, LAMBDA entry: entry # item)
Edit(queue, unknown, history, journal) ==
    [queue |-> queue, unknown |-> unknown, history |-> history, journal |-> journal]
NoEdit == Edit(Empty, {}, {}, "none")

Snapshot(queue, unknown, history, writer) ==
    LET journal == IF writer.phase \in {"armed", "prefix"} THEN writer.item ELSE "none"
    IN Edit(Without(queue, journal), unknown, history, journal)

Init ==
    delivery = [queue |-> <<"a">>, unknown |-> {}, writer |-> Idle,
                disk |-> Edit(<<"a">>, {}, {}, "none"), staged |-> NoEdit, saving |-> FALSE,
                accepted |-> {"a"}, removed |-> {}, history |-> {},
                permission |-> TRUE, model |-> TRUE, permitted |-> TRUE,
                dirtyPipe |-> FALSE, polluted |-> FALSE, unauthorizedResend |-> FALSE, lost |-> {},
                crashed |-> FALSE]

StageEnqueue ==
    /\ ~delivery.saving /\ "b" \notin delivery.accepted
    /\ delivery' = [delivery EXCEPT !.saving = TRUE,
           !.staged = Snapshot(Append(delivery.queue, "b"), delivery.unknown, delivery.history, delivery.writer)]

PublishEnqueue ==
    /\ delivery.saving
    /\ LET stage == delivery.staged
           queue == IF stage.journal \in AsSet(delivery.queue)
                    THEN <<stage.journal>> \o stage.queue ELSE stage.queue
       IN delivery' = [delivery EXCEPT !.saving = FALSE, !.disk = stage,
                         !.queue = queue, !.unknown = stage.unknown,
                         !.accepted = @ \cup {"b"}, !.staged = NoEdit]

CanEdit == ~delivery.saving
CanWrite == CanEdit \/ ~SerialQueue
Confirmed == delivery.permission /\ delivery.model

Take ==
    /\ CanEdit /\ delivery.writer = Idle /\ Len(delivery.queue) > 0 /\ Confirmed
    /\ delivery' = [delivery EXCEPT !.writer = [item |-> Head(delivery.queue), phase |-> "claimed"]]

Journal ==
    /\ CanEdit /\ delivery.writer.phase = "claimed"
    /\ Len(delivery.queue) > 0 /\ delivery.writer.item = Head(delivery.queue) /\ Confirmed
    /\ LET writer == [delivery.writer EXCEPT !.phase = "armed"]
       IN delivery' = [delivery EXCEPT !.writer = writer,
                        !.disk = Snapshot(delivery.queue, delivery.unknown, delivery.history, writer)]

WritePrefix ==
    /\ CanWrite /\ delivery.writer.phase = "armed" /\ Confirmed
    /\ Len(delivery.queue) > 0 /\ delivery.writer.item = Head(delivery.queue)
    /\ delivery' = [delivery EXCEPT !.writer.phase = "prefix"]

Report ==
    \E permission, model \in BOOLEAN :
        delivery' = [delivery EXCEPT !.permission = permission, !.model = model]

CommitJson ==
    /\ CanWrite
    /\ delivery.writer.phase \in {"armed", "prefix"}
    /\ Len(delivery.queue) > 0 /\ delivery.writer.item = Head(delivery.queue)
    /\ ((delivery.writer.phase = "armed" \/ CheckAtCommit) => Confirmed)
    /\ delivery' = [delivery EXCEPT !.writer.phase = "delimiter",
                    !.queue = Without(@, delivery.writer.item),
                    !.history = @ \cup {delivery.writer.item},
                    !.permitted = @ /\ Confirmed, !.polluted = @ \/ delivery.dirtyPipe,
                    !.dirtyPipe = FALSE]

FinishDelimiter ==
    /\ CanWrite /\ delivery.writer.phase = "delimiter"
    /\ delivery' = [delivery EXCEPT !.writer = Idle,
                     !.disk = Edit(delivery.queue, delivery.unknown, delivery.history, "none")]

LoseDelimiter ==
    /\ CanWrite /\ delivery.writer.phase = "delimiter"
    /\ LET unknown == delivery.unknown \cup {delivery.writer.item}
       IN delivery' = [delivery EXCEPT !.writer = Idle, !.unknown = unknown,
                         !.lost = @ \cup {delivery.writer.item}, !.disk = Edit(delivery.queue, unknown, delivery.history, "none")]

Abandon ==
    /\ CanWrite /\ delivery.writer.phase \in {"claimed", "armed", "prefix"}
    /\ (~Confirmed \/ Len(delivery.queue) = 0 \/ delivery.writer.item # First(delivery.queue))
    /\ delivery' = [delivery EXCEPT !.writer = Idle,
                     !.dirtyPipe = @ \/ (delivery.writer.phase = "prefix" /\ ~DiscardPartial),
                     !.disk = Edit(delivery.queue, delivery.unknown, delivery.history, "none")]

Promote ==
    /\ CanEdit /\ delivery.queue = <<"a", "b">>
    /\ delivery.writer.phase \in {"claimed", "armed", "prefix"}
    /\ LET queue == IF KeepPreempted THEN <<"b", "a">> ELSE <<"b">>
       IN delivery' = [delivery EXCEPT !.queue = queue,
                        !.disk = Snapshot(queue, delivery.unknown, delivery.history, delivery.writer)]

Remove(item) ==
    /\ CanEdit /\ item \in AsSet(delivery.queue) \cup delivery.unknown
    /\ LET queue == Without(delivery.queue, item)
           unknown == delivery.unknown \ {item}
       IN delivery' = [delivery EXCEPT !.queue = queue, !.unknown = unknown,
                         !.removed = @ \cup {item}, !.lost = @ \ {item},
                         !.disk = Snapshot(queue, unknown, delivery.history,
                                      IF delivery.writer.item = item THEN Idle ELSE delivery.writer)]

Crash ==
    /\ ~delivery.crashed
    /\ LET disk == delivery.disk
           recovered == IF disk.journal = "none" THEN {} ELSE {disk.journal} \ disk.history
       IN delivery' = [delivery EXCEPT !.crashed = TRUE, !.writer = Idle, !.dirtyPipe = FALSE,
                        !.saving = FALSE, !.staged = NoEdit,
                        !.queue = disk.queue, !.unknown = disk.unknown \cup recovered,
                        !.history = disk.history]

Resend(item, explicit) ==
    /\ CanEdit /\ item \in delivery.unknown /\ (explicit \/ ~RequireExplicitResend)
    /\ LET queue == Append(delivery.queue, item)
           unknown == delivery.unknown \ {item}
       IN delivery' = [delivery EXCEPT !.queue = queue, !.unknown = unknown,
                        !.unauthorizedResend = @ \/ ~explicit, !.lost = @ \ {item},
                        !.disk = Snapshot(queue, unknown, delivery.history, delivery.writer)]

Next ==
    \/ StageEnqueue \/ PublishEnqueue \/ Take \/ Journal \/ WritePrefix \/ Report
    \/ CommitJson \/ FinishDelimiter \/ LoseDelimiter \/ Abandon \/ Promote \/ Crash
    \/ \E item \in Items : Remove(item)
    \/ \E item \in Items, explicit \in BOOLEAN : Resend(item, explicit)

Spec == Init /\ [][Next]_delivery

ConfirmedAtJsonBoundary == delivery.permitted
FrameNeverSharesAnAbandonedPrefix == ~delivery.polluted
UnknownNeedsExplicitResend == ~delivery.unauthorizedResend

AcceptedItemsSurvive ==
    delivery.accepted \subseteq
        AsSet(delivery.queue) \cup delivery.unknown \cup delivery.history \cup delivery.removed

QueueHasNoDuplicates == Cardinality(AsSet(delivery.queue)) = Len(delivery.queue)
UnknownIsNotWaiting == AsSet(delivery.queue) \cap delivery.unknown = {}
UncertainDeliverySurvives == delivery.lost \subseteq delivery.unknown
====
