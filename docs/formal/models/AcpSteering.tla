---- MODULE AcpSteering ----
(* acp.rs steer_or_queue and run_claimed_prompt. One active turn, one
   insertion, either RPC may reply first. The adapter controls task lifetime. *)
CONSTANT CancelOnInsert
VARIABLES active, item, cancelled, stopped, finished, primaryDone
vars == <<active, item, cancelled, stopped, finished, primaryDone>>
Init == active = TRUE /\ item = "new" /\ cancelled = FALSE /\ stopped = FALSE /\ finished = FALSE /\ primaryDone = FALSE
Insert == /\ item = "new" /\ active /\ ~primaryDone
          /\ item' \in {"sent", "queued"}
          /\ cancelled' = CancelOnInsert
          /\ UNCHANGED <<active, stopped, finished, primaryDone>>
Ack == /\ item = "sent" /\ item' \in {"ack", "queued", "unknown"}
       /\ UNCHANGED <<active, cancelled, stopped, finished, primaryDone>>
Stop == /\ active /\ ~stopped /\ stopped' = TRUE /\ cancelled' = TRUE
        /\ UNCHANGED <<active, item, finished, primaryDone>>
PrimaryReply == /\ active /\ ~primaryDone /\ primaryDone' = TRUE
                /\ UNCHANGED <<active, item, cancelled, stopped, finished>>
Finish == /\ active /\ primaryDone /\ item # "sent" /\ active' = FALSE /\ finished' = TRUE
          /\ UNCHANGED <<item, cancelled, stopped, primaryDone>>
Spec == Init /\ [][Insert \/ Ack \/ Stop \/ PrimaryReply \/ Finish]_vars
OnlyExplicitStop == cancelled => stopped
PrimaryOwnsTurn == (active = ~finished) /\ (finished => (primaryDone /\ item # "sent"))
====
