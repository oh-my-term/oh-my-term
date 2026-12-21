---- MODULE AcpChunkBatch ----
EXTENDS Naturals, Sequences
CONSTANT FlushBeforeBoundary
VARIABLES pos, pending, committed
vars == <<pos, pending, committed>>
source == <<"thought", "thought", "answer", "tool", "answer", "reply">>
Init == pos = 0 /\ pending = <<>> /\ committed = <<>>
Read ==
    /\ pos < Len(source)
    /\ pos' = pos + 1
    /\ LET x == source[pos+1]
           text == x \in {"thought","answer"}
           join == text /\ (pending = <<>> \/ pending[1] = x)
       IN IF join
          THEN /\ pending' = Append(pending, x) /\ committed' = committed
          ELSE IF text
               THEN /\ committed' = committed \o pending /\ pending' = <<x>>
               ELSE /\ committed' = Append(IF FlushBeforeBoundary THEN committed \o pending ELSE committed, x)
                    /\ pending' = IF FlushBeforeBoundary THEN <<>> ELSE pending
Flush ==
    /\ pending # <<>>
    /\ committed' = committed \o pending
    /\ pending' = <<>>
    /\ UNCHANGED pos
Spec == Init /\ [][Read \/ Flush]_vars
Ordered == committed \o pending = SubSeq(source, 1, pos)
====
