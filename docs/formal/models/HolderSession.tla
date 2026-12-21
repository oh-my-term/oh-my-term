---------------------------- MODULE HolderSession ----------------------------
EXTENDS Naturals
CONSTANT SharedHolder
VARIABLES transport, viewer, agent, output, seen
vars == <<transport, viewer, agent, output, seen>>
Init == /\ transport = 1 /\ viewer = 1 /\ agent = TRUE /\ output = 0 /\ seen = 0
Disconnect == /\ viewer # 0
              /\ viewer' = 0
              /\ agent' = IF SharedHolder THEN agent ELSE FALSE
              /\ UNCHANGED <<transport, output, seen>>
Reconnect == /\ viewer = 0 /\ transport < 3
             /\ transport' = transport + 1 /\ viewer' = transport'
             /\ seen' = output /\ UNCHANGED <<output, agent>>
Produce == /\ agent /\ output < 3 /\ output' = output + 1
           /\ seen' = IF viewer = 0 THEN seen ELSE output'
           /\ UNCHANGED <<transport, viewer, agent>>
Next == Disconnect \/ Reconnect \/ Produce
Spec == Init /\ [][Next]_vars
AgentSurvives == agent
ReplayCaughtUp == viewer = 0 \/ seen = output
=============================================================================
