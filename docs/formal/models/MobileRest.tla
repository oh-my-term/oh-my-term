----------------------------- MODULE MobileRest -----------------------------
EXTENDS Naturals
CONSTANT GuardEpoch
VARIABLES visible, epoch, pending, parked
vars == <<visible, epoch, pending, parked>>
Init == visible = TRUE /\ epoch = 0 /\ pending = {} /\ parked = FALSE
Hide == visible /\ epoch < 4 /\ visible' = FALSE /\ epoch' = epoch + 1
        /\ pending' = pending \cup {epoch'} /\ UNCHANGED parked
Resume == ~visible /\ visible' = TRUE /\ parked' = FALSE /\ UNCHANGED <<epoch, pending>>
Finish == \E t \in pending :
          /\ pending' = pending \ {t}
          /\ parked' = (parked \/ ~GuardEpoch \/ (~visible /\ t = epoch))
          /\ UNCHANGED <<visible, epoch>>
Next == Hide \/ Resume \/ Finish \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
VisibleNeverParked == visible => parked = FALSE
=============================================================================
