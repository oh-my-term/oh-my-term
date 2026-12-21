// Pure classifier for two-finger touch gestures on the terminal. Called by
// initGestures() (which lives on TerminalApp, see sidebar.js).
//
// Given two start points, two current points, and a line height in px,
// returns {mode: 'pending'|'scroll'|'zoom', ...metrics}.
//
// Thresholds:
//   MOVE_PX        — min motion (px) before we classify
//   SCALE_DEADZONE — pinch triggers when |1 - dist ratio| exceeds this
//   SCROLL_AXIS_RATIO — |Δy| must dominate |Δx| by this factor

function classifyTwoFinger(startPts, curPts, lineHeight) {
    const MOVE_PX = 8;
    const SCALE_DEADZONE = 0.06;
    const SCROLL_AXIS_RATIO = 1.3;

    const dx0 = curPts[0].x - startPts[0].x;
    const dy0 = curPts[0].y - startPts[0].y;
    const dx1 = curPts[1].x - startPts[1].x;
    const dy1 = curPts[1].y - startPts[1].y;

    const maxMove = Math.max(
        Math.hypot(dx0, dy0),
        Math.hypot(dx1, dy1)
    );
    if (maxMove < MOVE_PX) return { mode: 'pending' };

    const startDist = Math.hypot(
        startPts[1].x - startPts[0].x,
        startPts[1].y - startPts[0].y
    );
    const curDist = Math.hypot(
        curPts[1].x - curPts[0].x,
        curPts[1].y - curPts[0].y
    );
    const scale = startDist > 0 ? curDist / startDist : 1;
    const pinchMagnitude = Math.abs(scale - 1);

    const sameVertical = Math.sign(dy0) === Math.sign(dy1) && Math.sign(dy0) !== 0;
    const avgDy = (dy0 + dy1) / 2;
    const avgDx = (dx0 + dx1) / 2;
    const verticalDominant = Math.abs(avgDy) >= SCROLL_AXIS_RATIO * Math.abs(avgDx);

    if (pinchMagnitude > SCALE_DEADZONE && pinchMagnitude > Math.abs(avgDy) / 50) {
        return { mode: 'zoom', scale };
    }
    if (sameVertical && verticalDominant) {
        const lines = -Math.round(avgDy / Math.max(1, lineHeight));
        if (lines !== 0) return { mode: 'scroll', scrollLines: lines };
    }
    return { mode: 'pending' };
}
