---- MODULE HolderRetirement ----
\* Holder admission, async startup, and transport replacement share a single seat.
CONSTANT CheckPending
VARIABLES seat, job, transport
vars == <<seat, job, transport>>
Init == /\ seat = "old" /\ job = "none" /\ transport = "old"
Upgrade == /\ transport = "old" /\ transport' = "new"
           /\ UNCHANGED <<seat, job>>
Admit == /\ seat = "old" /\ job = "none" /\ job' = "pending"
         /\ UNCHANGED <<seat, transport>>
Start == /\ job = "pending" /\ job' = "running"
         /\ UNCHANGED <<seat, transport>>
Finish == /\ job = "running" /\ job' = "none"
          /\ UNCHANGED <<seat, transport>>
Retire == /\ transport = "new" /\ seat = "old"
          /\ job # "running" /\ (CheckPending => job # "pending")
          /\ seat' = "free" /\ UNCHANGED <<transport, job>>
Activate == /\ seat = "free" /\ seat' = "new"
            /\ UNCHANGED <<transport, job>>
Spec == Init /\ [][Upgrade \/ Admit \/ Start \/ Finish \/ Retire \/ Activate]_vars
        /\ WF_vars(Retire) /\ WF_vars(Activate)
KeepWork == job # "none" => seat = "old"
EventuallyActivated == (<>[](transport = "new" /\ job = "none")) => <>(seat = "new")
====
