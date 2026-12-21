---- MODULE AcpHistory ----
EXTENDS Naturals, Sequences

\* omtc/src/acp.rs 提供设备历史。omta acp_history.js、acp_history_cache.js
\* 与 acp_transcript.js 分别处理分页、缓存事务和显示边界。
\* 设备保留完整历史，或只保留 3 以后且缓存只保留 1。一次缓存查询
\* 可以与重新订阅、换代或点击翻页交错。事件正文只抽象为一个分段边界。
CONSTANTS CheckOwner, CheckOrder, KeepLiveCursor, KeepResumePrefix, ConfirmArchiveFloor, SplitArchive,
          TrackManualIntent
VARIABLES epoch, viewer, latest, cursor, rows, issued, active, pending, stale, resume, resumeFloor, history
vars == <<epoch, viewer, latest, cursor, rows, issued, active, pending, stale, resume, resumeFloor, history>>

NoArchiveRead == [before |-> 0, viewer |-> 0, epoch |-> 0, manual |-> FALSE, initialManual |-> FALSE]

Init ==
    /\ epoch = 1 /\ viewer = 1
    /\ latest = 4 /\ cursor = 4 /\ rows = <<3, 4>>
    /\ issued = 0 /\ active = [kind \in {"page", "detail"} |-> 0]
    /\ pending = {} /\ stale = FALSE
    /\ resume = [viewer |-> 0, epoch |-> 0, through |-> 0] /\ resumeFloor = 0
    /\ history \in {[floor |-> floor, confirmed |-> FALSE, read |-> NoArchiveRead,
                     boundary |-> 0, missedClick |-> FALSE] :
                      floor \in {1, 3}}

Read(kind) ==
    /\ issued < 2
    /\ kind = "detail" \/ Head(rows) > 1
    /\ issued' = issued + 1
    /\ active' = [active EXCEPT ![kind] = issued']
    /\ pending' = pending \cup {[id |-> issued', kind |-> kind, before |-> Head(rows),
                              epoch |-> epoch, viewer |-> viewer]}
    /\ UNCHANGED <<epoch, viewer, latest, cursor, rows, stale, resume, resumeFloor, history>>

Receive(req) ==
    LET owns == req.viewer = viewer /\ req.epoch = epoch /\ active[req.kind] = req.id
        page == req.kind = "page"
        accept == (owns \/ ~CheckOwner)
                  /\ (~page \/ req.before = Head(rows) \/ ~CheckOrder)
        reachedFloor == accept /\ page /\ req.before <= history.floor
    IN  /\ pending' = pending \ {req}
        /\ stale' = (stale \/ (accept /\ ~owns))
        /\ cursor' = IF accept /\ ~KeepLiveCursor THEN req.before ELSE cursor
        /\ rows' = IF accept /\ page /\ ~reachedFloor THEN <<req.before - 1>> \o rows ELSE rows
        /\ history' = IF reachedFloor THEN [history EXCEPT !.confirmed = TRUE] ELSE history
        /\ UNCHANGED <<epoch, viewer, latest, issued, active, resume, resumeFloor>>

Live ==
    /\ latest < 7 /\ cursor = latest
    /\ latest' = latest + 1 /\ cursor' = latest'
    /\ rows' = Append(rows, latest')
    /\ UNCHANGED <<epoch, viewer, issued, active, pending, stale, resume, resumeFloor, history>>

LoseLive ==
    /\ latest < 7 /\ latest' = latest + 1
    /\ UNCHANGED <<epoch, viewer, cursor, rows, issued, active, pending, stale, resume, resumeFloor, history>>

StartResume ==
    /\ viewer < 3 /\ cursor < latest /\ viewer' = viewer + 1
    /\ resume' = [viewer |-> viewer', epoch |-> epoch, through |-> latest]
    /\ resumeFloor' = Head(rows)
    /\ IF KeepResumePrefix THEN UNCHANGED <<cursor, rows, history>>
       ELSE /\ cursor' = latest /\ rows' = <<latest>>
            /\ history' = [history EXCEPT !.boundary = 0]
    /\ UNCHANGED <<epoch, latest, issued, active, pending, stale>>

ResumePage ==
    /\ resume.viewer = viewer /\ resume.epoch = epoch /\ cursor < resume.through
    /\ cursor' = IF cursor + 2 < resume.through THEN cursor + 2 ELSE resume.through
    /\ rows' = rows \o [i \in 1..(cursor' - cursor) |-> cursor + i]
    /\ UNCHANGED <<epoch, viewer, latest, issued, active, pending, stale, resume, resumeFloor, history>>

CacheFirst ==
    /\ Head(rows) > history.floor
    /\ rows' = <<Head(rows) - 1>> \o rows
    /\ UNCHANGED <<epoch, viewer, latest, cursor, issued, active, pending, stale, resume, resumeFloor, history>>

ReadArchive(manual) ==
    /\ history.floor = 3 /\ Head(rows) = history.floor
    /\ history.read = NoArchiveRead
    /\ history.confirmed \/ ~ConfirmArchiveFloor
    /\ history' = [history EXCEPT !.read = [before |-> Head(rows), viewer |-> viewer, epoch |-> epoch,
                                          manual |-> manual, initialManual |-> manual]]
    /\ UNCHANGED <<epoch, viewer, latest, cursor, rows, issued, active, pending, stale, resume, resumeFloor>>

ClickArchive ==
    LET req == history.read
    IN  /\ req.viewer = viewer /\ req.epoch = epoch /\ req.before = Head(rows)
        /\ ~req.manual
        /\ history' = [history EXCEPT !.read.manual = TRUE]
        /\ UNCHANGED <<epoch, viewer, latest, cursor, rows, issued, active, pending, stale, resume, resumeFloor>>

ReceiveArchive ==
    LET req == history.read
        owns == req.viewer = viewer /\ req.epoch = epoch
        applicable == (owns \/ ~CheckOwner) /\ req.before = Head(rows)
        accept == applicable /\ IF TrackManualIntent THEN req.manual ELSE req.initialManual
    IN  /\ req # NoArchiveRead
        /\ stale' = stale \/ (accept /\ ~owns)
        /\ rows' = IF accept THEN <<1>> \o rows ELSE rows
        /\ cursor' = IF accept /\ ~KeepLiveCursor THEN 1 ELSE cursor
        /\ history' = [history EXCEPT !.read = NoArchiveRead,
                       !.missedClick = @ \/ (applicable /\ req.manual /\ ~accept),
                       !.boundary = IF accept /\ SplitArchive THEN req.before ELSE history.boundary]
        /\ UNCHANGED <<epoch, viewer, latest, issued, active, pending, resume, resumeFloor>>

Reconnect ==
    /\ viewer < 3 /\ viewer' = viewer + 1
    /\ UNCHANGED <<epoch, latest, cursor, rows, issued, active, pending, stale, resume, resumeFloor, history>>

Reset ==
    /\ epoch = 1 /\ epoch' = 2
    /\ latest' = 4 /\ cursor' = 4 /\ rows' = <<3, 4>>
    /\ resumeFloor' = 0
    /\ history' = [history EXCEPT !.confirmed = FALSE, !.boundary = 0]
    /\ UNCHANGED <<viewer, issued, active, pending, stale, resume>>

Next ==
    \/ Live \/ LoseLive \/ StartResume \/ ResumePage \/ CacheFirst \/ Reset \/ Reconnect
    \/ \E manual \in BOOLEAN : ReadArchive(manual)
    \/ ClickArchive \/ ReceiveArchive
    \/ \E kind \in {"page", "detail"} : Read(kind)
    \/ \E req \in pending : Receive(req)

Spec == Init /\ [][Next]_vars
OnlyCurrentRequest == ~stale
LiveCursor == cursor = rows[Len(rows)] /\ cursor <= latest
OrderedPages ==
    \A i \in 2..Len(rows) :
        rows[i] = rows[i-1] + 1 \/ (history.floor = 3 /\ rows[i-1] = 1 /\ rows[i] = 3)
ResumedPrefix == resumeFloor = 0 \/ Head(rows) <= resumeFloor
ArchiveConfirmed == (history.floor = 3 /\ Head(rows) = 1) => history.confirmed
SeparateSegments ==
    \A i \in 2..Len(rows) : (rows[i] > rows[i-1] + 1) <=> (history.boundary = rows[i])
ArchiveClickIsApplied == ~history.missedClick
====
