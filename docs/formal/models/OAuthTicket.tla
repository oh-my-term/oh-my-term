---- MODULE OAuthTicket ----
EXTENDS Naturals

VARIABLES state, ticket, version, ticketVersion, redeemed, wrongContext

Contexts == {"matching-flow", "wrong-nonce", "wrong-provider", "wrong-purpose"}
vars == <<state, ticket, version, ticketVersion, redeemed, wrongContext>>

Init ==
    /\ state = "issued"
    /\ ticket = "absent"
    /\ version = 0
    /\ ticketVersion = 0
    /\ redeemed = 0
    /\ wrongContext = FALSE

Exchange(ctx) ==
    /\ state = "issued"
    /\ ctx = "matching-flow"
    /\ state' = "consumed"
    /\ ticket' = "issued"
    /\ ticketVersion' = version
    /\ UNCHANGED <<version, redeemed, wrongContext>>

Consume(ctx) ==
    /\ ticket = "issued"
    /\ ctx = "matching-flow"
    /\ ticketVersion = version
    /\ ticket' = "consumed"
    /\ redeemed' = redeemed + 1
    /\ wrongContext' = (wrongContext \/ ctx # "matching-flow" \/ ticketVersion # version)
    /\ UNCHANGED <<state, version, ticketVersion>>

Expire ==
    /\ state' = IF state = "issued" THEN "expired" ELSE state
    /\ ticket' = IF ticket = "issued" THEN "expired" ELSE ticket
    /\ UNCHANGED <<version, ticketVersion, redeemed, wrongContext>>

Revoke ==
    /\ version < 2
    /\ version' = version + 1
    /\ UNCHANGED <<state, ticket, ticketVersion, redeemed, wrongContext>>

Next == Expire \/ Revoke \/ (\E c \in Contexts : Exchange(c) \/ Consume(c))
Spec == Init /\ [][Next]_vars
AtMostOneRedemption == redeemed <= 1
RedemptionRequiresBoundFlow == ~wrongContext
====
