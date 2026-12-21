---- MODULE OsanNativeProbe ----
EXTENDS Naturals, FiniteSets

CONSTANTS CleanupLateListener, GuardStatusOwner, CheckCancelBeforeInvoke

ProbeIds == {1, 2}
Forms == {1, 2}

VARIABLES
    form,
    activeProbe,
    phase,
    probeForm,
    listenerPending,
    listenerActive,
    nativeActive,
    listenerLeaked,
    staleStatusApplied,
    fetchedAfterCancel

vars == <<form, activeProbe, phase, probeForm, listenerPending, listenerActive,
          nativeActive, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

Init ==
    /\ form = 1
    /\ activeProbe = 0
    /\ phase = [p \in ProbeIds |-> "idle"]
    /\ probeForm = [p \in ProbeIds |-> 0]
    /\ listenerPending = [p \in ProbeIds |-> FALSE]
    /\ listenerActive = [p \in ProbeIds |-> FALSE]
    /\ nativeActive = [p \in ProbeIds |-> FALSE]
    /\ listenerLeaked = FALSE
    /\ staleStatusApplied = FALSE
    /\ fetchedAfterCancel = FALSE

StartProbe(p) ==
    /\ phase[p] = "idle"
    /\ activeProbe' = p
    /\ phase' = [q \in ProbeIds |->
        IF q = p THEN "key_lookup"
        ELSE IF q = activeProbe /\ phase[q] \in {"key_lookup", "consent", "registering", "in_flight"}
             THEN "cancelled"
             ELSE phase[q]]
    /\ probeForm' = [probeForm EXCEPT ![p] = form]
    /\ listenerActive' = [q \in ProbeIds |->
        IF q = activeProbe THEN FALSE ELSE listenerActive[q]]
    /\ nativeActive' = [q \in ProbeIds |->
        IF q = activeProbe THEN FALSE ELSE nativeActive[q]]
    /\ UNCHANGED <<form, listenerPending, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

EditForm ==
    /\ form = 1
    /\ form' = 2
    /\ activeProbe' = 0
    /\ phase' = [q \in ProbeIds |->
        IF q = activeProbe /\ phase[q] \in {"key_lookup", "consent", "registering", "in_flight"}
        THEN "cancelled"
        ELSE phase[q]]
    /\ listenerActive' = [q \in ProbeIds |->
        IF q = activeProbe THEN FALSE ELSE listenerActive[q]]
    /\ nativeActive' = [q \in ProbeIds |->
        IF q = activeProbe THEN FALSE ELSE nativeActive[q]]
    /\ UNCHANGED <<probeForm, listenerPending, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

KeyLookupDone(p) ==
    /\ phase[p] = "key_lookup"
    /\ phase' = [phase EXCEPT ![p] = "consent"]
    /\ UNCHANGED <<form, activeProbe, probeForm, listenerPending, listenerActive,
                   nativeActive, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

ConsentApprove(p) ==
    /\ phase[p] = "consent"
    /\ phase' = [phase EXCEPT ![p] = "registering"]
    /\ listenerPending' = [listenerPending EXCEPT ![p] = TRUE]
    /\ UNCHANGED <<form, activeProbe, probeForm, listenerActive,
                   nativeActive, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

ConsentReject(p) ==
    /\ phase[p] = "consent"
    /\ phase' = [phase EXCEPT ![p] = "done"]
    /\ activeProbe' = IF activeProbe = p THEN 0 ELSE activeProbe
    /\ UNCHANGED <<form, probeForm, listenerPending, listenerActive,
                   nativeActive, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

ListenResolve(p) ==
    /\ listenerPending[p]
    /\ listenerPending' = [listenerPending EXCEPT ![p] = FALSE]
    /\ IF phase[p] = "registering" THEN
        /\ listenerActive' = [listenerActive EXCEPT ![p] = TRUE]
        /\ UNCHANGED <<phase, nativeActive, listenerLeaked, fetchedAfterCancel>>
       ELSE
        /\ IF CleanupLateListener THEN
            /\ listenerActive' = [listenerActive EXCEPT ![p] = FALSE]
            /\ UNCHANGED listenerLeaked
           ELSE
            /\ listenerActive' = [listenerActive EXCEPT ![p] = TRUE]
            /\ listenerLeaked' = TRUE
        /\ IF ~CheckCancelBeforeInvoke THEN
            /\ nativeActive' = [nativeActive EXCEPT ![p] = TRUE]
            /\ fetchedAfterCancel' = TRUE
           ELSE
            /\ UNCHANGED <<nativeActive, fetchedAfterCancel>>
        /\ UNCHANGED phase
    /\ UNCHANGED <<form, activeProbe, probeForm, staleStatusApplied>>

InvokeFetch(p) ==
    /\ phase[p] = "registering"
    /\ ~listenerPending[p]
    /\ listenerActive[p]
    /\ phase' = [phase EXCEPT ![p] = "in_flight"]
    /\ nativeActive' = [nativeActive EXCEPT ![p] = TRUE]
    /\ UNCHANGED <<form, activeProbe, probeForm, listenerPending, listenerActive,
                   listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

TimeoutOrCancel(p) ==
    /\ phase[p] \in {"key_lookup", "consent", "registering", "in_flight"}
    /\ phase' = [phase EXCEPT ![p] = "cancelled"]
    /\ activeProbe' = IF activeProbe = p THEN 0 ELSE activeProbe
    /\ listenerActive' = [listenerActive EXCEPT ![p] = FALSE]
    /\ nativeActive' = [nativeActive EXCEPT ![p] = FALSE]
    /\ UNCHANGED <<form, probeForm, listenerPending, listenerLeaked, staleStatusApplied, fetchedAfterCancel>>

HeadersDone(p) ==
    /\ phase[p] \in {"in_flight", "cancelled"}
    /\ (nativeActive[p] \/ (~GuardStatusOwner /\ phase[p] = "cancelled"))
    /\ IF GuardStatusOwner /\ (activeProbe # p \/ probeForm[p] # form) THEN
        /\ nativeActive' = [nativeActive EXCEPT ![p] = FALSE]
        /\ listenerActive' = [listenerActive EXCEPT ![p] = FALSE]
        /\ UNCHANGED <<phase, activeProbe, staleStatusApplied>>
       ELSE
        /\ staleStatusApplied' = (staleStatusApplied \/ activeProbe # p \/ probeForm[p] # form)
        /\ phase' = [phase EXCEPT ![p] = "done"]
        /\ activeProbe' = IF activeProbe = p THEN 0 ELSE activeProbe
        /\ nativeActive' = [nativeActive EXCEPT ![p] = FALSE]
        /\ listenerActive' = [listenerActive EXCEPT ![p] = FALSE]
    /\ UNCHANGED <<form, probeForm, listenerPending, listenerLeaked, fetchedAfterCancel>>

Next ==
    \/ EditForm
    \/ \E p \in ProbeIds :
        \/ StartProbe(p)
        \/ KeyLookupDone(p)
        \/ ConsentApprove(p)
        \/ ConsentReject(p)
        \/ ListenResolve(p)
        \/ InvokeFetch(p)
        \/ TimeoutOrCancel(p)
        \/ HeadersDone(p)

Spec == Init /\ [][Next]_vars

NoLeakedListener == ~listenerLeaked
StatusMatchesCurrentForm == ~staleStatusApplied
CancelledBeforeRegisterNeverFetches == ~fetchedAfterCancel
====
