---- MODULE AcpNpxRepair ----
EXTENDS Naturals
\* acp/npx_repair.rs. One lock owner, one staged initialization and one
\* external npx completion before the final check. Local rename is atomic
\* per directory. No external changes within the final rename pair.
CONSTANT Recheck
VARIABLES phase, original, displaced
vars == <<phase, original, displaced>>
Init == /\ phase = "building" /\ original = "broken" /\ displaced = FALSE
External == /\ phase \in {"building", "verified"}
            /\ original = "broken" /\ original' = "healthy"
            /\ UNCHANGED <<phase, displaced>>
Probe == /\ phase = "building" /\ phase' \in {"verified", "failed"}
         /\ UNCHANGED <<original, displaced>>
Publish == /\ phase = "verified"
           /\ phase' = IF Recheck /\ original = "healthy" THEN "skipped" ELSE "backedUp"
           /\ displaced' = (phase' = "backedUp" /\ original = "healthy")
           /\ UNCHANGED original
Finish == /\ phase = "backedUp" /\ phase' \in {"repaired", "rollback"}
          /\ UNCHANGED <<original, displaced>>
Spec == Init /\ [][External \/ Probe \/ Publish \/ Finish]_vars
KeepHealthy == ~displaced
====
