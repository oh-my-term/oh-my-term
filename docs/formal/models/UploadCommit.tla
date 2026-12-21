---- MODULE UploadCommit ----
EXTENDS Naturals

CONSTANT Declared
VARIABLES phase, nextIndex, written, destination

vars == <<phase, nextIndex, written, destination>>

Init ==
    /\ phase = "idle"
    /\ nextIndex = 0
    /\ written = 0
    /\ destination = "original"

\* A normal upload stages bytes separately. Ordering and total length are
\* checked before finalization. The editor's write-in-place mode is separate.
Chunk(index, size, final) ==
    /\ phase \in {"idle", "staging"}
    /\ LET total == written + size
           valid == index = nextIndex /\ total <= Declared
       IN IF ~valid \/ (final /\ total # Declared)
          THEN /\ phase' = "failed"
               /\ UNCHANGED <<written, nextIndex, destination>>
          ELSE /\ phase' = IF final THEN "verified" ELSE "staging"
               /\ written' = total
               /\ nextIndex' = nextIndex + 1
               /\ UNCHANGED destination

Publish ==
    /\ phase = "verified"
    /\ phase' = "complete"
    /\ destination' = "replacement"
    /\ UNCHANGED <<written, nextIndex>>

CancelOrIoError ==
    /\ phase \in {"idle", "staging", "verified"}
    /\ phase' = "failed"
    /\ UNCHANGED <<written, nextIndex, destination>>

Next ==
    \/ \E i \in 0..Declared, size \in 0..Declared, final \in BOOLEAN :
        /\ nextIndex <= Declared
        /\ Chunk(i, size, final)
    \/ Publish
    \/ CancelOrIoError
Spec == Init /\ [][Next]_vars
OriginalUntilCommit == destination = "replacement" => (phase = "complete" /\ written = Declared)
BytesNeverExceedLimit == written <= Declared
====
