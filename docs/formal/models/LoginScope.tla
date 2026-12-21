---- MODULE LoginScope ----
EXTENDS Naturals

CONSTANTS GuardEdit, DropToken, GuardMethods, GuardRetry, GuardStatus
VARIABLES revision, verified, root, bearer, pending, methods, user, retried

vars == <<revision, verified, root, bearer, pending, methods, user, retried>>

Init ==
    /\ revision = 1 /\ verified = 0
    /\ root = "A" /\ bearer = "A"
    /\ pending = {"methods", "status", "wrongNode"}
    /\ methods = "none" /\ user = "none" /\ retried = "none"

StartCheck ==
    /\ verified = 0 /\ root = "A"
    /\ verified' = revision
    /\ UNCHANGED <<revision, root, bearer, pending, methods, user, retried>>

Edit ==
    /\ revision = 1 /\ root = "A"
    /\ revision' = 2
    /\ UNCHANGED <<verified, root, bearer, pending, methods, user, retried>>

FinishCheck ==
    /\ verified # 0 /\ root = "A"
    /\ IF GuardEdit /\ verified # revision THEN
          /\ verified' = 0
          /\ UNCHANGED <<root, bearer, methods, user>>
       ELSE
          /\ root' = "B"
          /\ bearer' = IF DropToken THEN "none" ELSE bearer
          /\ methods' = "none" /\ user' = "none"
          /\ UNCHANGED verified
    /\ UNCHANGED <<revision, pending, retried>>

OldReply(kind) ==
    /\ kind \in pending
    /\ pending' = pending \ {kind}
    /\ methods' = IF kind = "methods" /\ (~GuardMethods \/ root = "A")
                  THEN "A" ELSE methods
    /\ user' = IF kind = "status" /\ (~GuardStatus \/ root = "A")
               THEN "A" ELSE user
    /\ retried' = IF kind = "wrongNode" /\ (~GuardRetry \/ root = "A")
                  THEN root ELSE retried
    /\ UNCHANGED <<revision, verified, root, bearer>>

Next == StartCheck \/ Edit \/ FinishCheck \/ (\E kind \in pending : OldReply(kind))
Spec == Init /\ [][Next]_vars

LatestAddress == root = "B" => verified = revision
MatchingToken == bearer \in {"none", root}
MatchingMethods == methods \in {"none", root}
MatchingStatus == user \in {"none", root}
RetryOriginalRoot == retried \in {"none", "A"}
====
