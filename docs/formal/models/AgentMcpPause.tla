---- MODULE AgentMcpPause ----
\* For one server, locked writers and atomic file replacement. A crash
\* releases the lock after either step. A live entry wins over a stale copy.
EXTENDS Naturals
VARIABLES live, saved, step
vars == <<live, saved, step>>
Init == live = TRUE /\ saved = FALSE /\ step = "idle"
Pause == /\ step = "idle" /\ live /\ saved' = TRUE /\ step' = "remove" /\ UNCHANGED live
Remove == /\ step = "remove" /\ live' = FALSE /\ step' = "idle" /\ UNCHANGED saved
Resume == /\ step = "idle" /\ ~live /\ saved /\ live' = TRUE /\ step' = "clean" /\ UNCHANGED saved
Clean == /\ step = "clean" /\ saved' = FALSE /\ step' = "idle" /\ UNCHANGED live
Crash == /\ step' = "idle" /\ UNCHANGED <<live,saved>>
Spec == Init /\ [][Pause \/ Remove \/ Resume \/ Clean \/ Crash]_vars
Recoverable == live \/ saved
====
