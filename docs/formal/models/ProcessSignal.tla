---- MODULE ProcessSignal ----
EXTENDS Naturals

CONSTANTS MatchGeneration, CheckRecordOwner
VARIABLES phase, owner, watch, record, request, published, handshake, signalled, wrongRecord
vars == <<phase, owner, watch, record, request, published, handshake, signalled, wrongRecord>>

\* 同一个进程号可以属于原进程 1、暂时空闲 0，随后被进程 2 复用。
Init == /\ phase = "snapshot"
        /\ owner = 1
        /\ watch = 0
        /\ record = "original"
        /\ request \in [takeover: BOOLEAN, originalVerified: BOOLEAN, replacementVerified: BOOLEAN]
        /\ published = FALSE
        /\ handshake = FALSE
        /\ signalled = {}
        /\ wrongRecord = FALSE

Register == /\ phase = "snapshot" /\ owner # 0
            /\ watch' = owner
            /\ phase' = "check"
            /\ UNCHANGED <<owner, record, request, published, handshake, signalled, wrongRecord>>

Verify == /\ phase = "check"
          /\ phase' = IF request.originalVerified /\ record = "original" /\ owner = 1
                      THEN "term" ELSE "abort"
          /\ UNCHANGED <<owner, watch, record, request, published, handshake, signalled, wrongRecord>>

Publish == /\ phase = "term" /\ request.takeover /\ ~published
           /\ request.replacementVerified
           /\ ((record = "original" /\ owner # 2) \/ (record = "missing" /\ owner # watch))
           /\ record' = "replacement"
           /\ published' = TRUE
           /\ UNCHANGED <<phase, owner, watch, request, handshake, signalled, wrongRecord>>

Handshake == /\ published /\ ~handshake
             /\ handshake' = TRUE
             /\ UNCHANGED <<phase, owner, watch, record, request, published, signalled, wrongRecord>>

Restore == /\ phase \in {"term", "grace", "kill", "wait"}
           /\ published /\ record = "replacement" /\ owner = watch
           /\ phase' = "abort"
           /\ record' = "original"
           /\ UNCHANGED <<owner, watch, request, published, handshake, signalled, wrongRecord>>

ExpectedRecord == IF request.takeover THEN "replacement" ELSE "original"

Signal == /\ phase \in {"term", "kill"}
          /\ (~request.takeover \/ handshake)
          /\ (IF CheckRecordOwner \/ ~request.takeover
              THEN record = ExpectedRecord ELSE record # "missing")
          /\ owner # 0
          /\ signalled' = IF MatchGeneration /\ owner # 1
                          THEN signalled ELSE signalled \union {owner}
          /\ wrongRecord' = (wrongRecord \/ (record # ExpectedRecord /\ (~MatchGeneration \/ owner = 1)))
          /\ phase' = IF phase = "term" THEN "grace" ELSE "wait"
          /\ UNCHANGED <<owner, watch, record, request, published, handshake>>

Timeout == /\ phase = "grace" /\ owner = watch
           /\ phase' = "kill"
           /\ UNCHANGED <<owner, watch, record, request, published, handshake, signalled, wrongRecord>>

Confirm == /\ phase \in {"term", "grace", "kill", "wait"}
           /\ owner # watch
           /\ (~request.takeover \/ (handshake /\ (phase # "term" \/ record = "replacement")))
           /\ phase' = "done"
           /\ UNCHANGED <<owner, watch, record, request, published, handshake, signalled, wrongRecord>>

Exit == /\ owner = 1 /\ owner' = 0
        /\ UNCHANGED <<phase, watch, record, request, published, handshake, signalled, wrongRecord>>

Reuse == /\ owner = 0 /\ owner' = 2
         /\ UNCHANGED <<phase, watch, record, request, published, handshake, signalled, wrongRecord>>

RecordChanged == /\ record' \in {"missing", "foreign"} \ {record}
                 /\ UNCHANGED <<phase, owner, watch, request, published, handshake, signalled, wrongRecord>>

Next == Register \/ Verify \/ Publish \/ Handshake \/ Restore \/ Signal \/ Timeout \/ Confirm
        \/ Exit \/ Reuse \/ RecordChanged
Spec == Init /\ [][Next]_vars

OnlyOriginalSignalled == signalled \subseteq {1}
AuthorizationRequired == (signalled # {}) =>
    (request.originalVerified /\ (~request.takeover \/ (request.replacementVerified /\ handshake)))
CurrentRecordRequired == ~wrongRecord
HandoffCanSignal == (phase = "term" /\ owner = 1 /\ handshake /\ record = "replacement") =>
    ENABLED Signal
OnlyOriginalExitConfirmed == (phase = "done") => (watch = 1 /\ owner # 1)
====
