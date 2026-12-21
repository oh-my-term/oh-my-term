import XCTest

/// Store screenshot rig (opt-in): drives the app through the pages that
/// make the App Store / Play listing shots, saving full-screen PNGs to
/// /tmp/omt-shots (NOT xcresult attachments — plain files are easier to
/// harvest from a headless run). The omts address, credentials and the demo
/// device fingerprint come from the process environment (OMT_IOS_SERVER /
/// OMT_IOS_USER / OMT_IOS_PASS / OMT_IOS_BOOTSTRAP_COMMIT) — nothing about a
/// real deployment is baked in here (issue #16 W7-08).
final class ScreenshotUITests: XCTestCase {

    private let username = ProcessInfo.processInfo.environment["OMT_IOS_USER"] ?? ""
    private let password = ProcessInfo.processInfo.environment["OMT_IOS_PASS"] ?? ""
    private let bootstrapCommit = ProcessInfo.processInfo.environment["OMT_IOS_BOOTSTRAP_COMMIT"] ?? ""
    private let server = ProcessInfo.processInfo.environment["OMT_IOS_SERVER"] ?? ""

    private func save(_ name: String) {
        let png = XCUIScreen.main.screenshot().pngRepresentation
        let dir = URL(fileURLWithPath: "/tmp/omt-shots", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try? png.write(to: dir.appendingPathComponent("\(name).png"))
    }

    private func tap(_ app: XCUIApplication, x: CGFloat, y: CGFloat) {
        // app-level normalized coordinate — windows.firstMatch may hit a
        // non-main window (keyboard/overlay) on iPad and swallow the tap
        app.coordinate(withNormalizedOffset: CGVector(dx: x, dy: y)).tap()
    }

    func testStoreScreens() {
        let app = XCUIApplication()
        app.launch()
        sleep(3)

        // --- first-run server setup (omts address), if any ------------------
        let connectBtn = app.buttons.matching(NSPredicate(format: "label CONTAINS 'Connect'")).firstMatch
        if connectBtn.waitForExistence(timeout: 20) && connectBtn.isHittable {
            let addr = app.textFields.firstMatch
            if addr.exists && addr.isHittable {
                addr.tap(); sleep(1)
                addr.typeText(String(repeating: "\u{8}", count: 80))  // clear stale value
                guard !server.isEmpty else {
                    XCTFail("OMT_IOS_SERVER is required: the app started on its first-run setup screen")
                    return
                }
                addr.typeText(server)
                sleep(1)
            }
            connectBtn.tap(); sleep(10)
        }

        // --- login ---------------------------------------------------------
        // WKWebView exposes web form fields to AX inconsistently — query first,
        // fall back to normalized coordinates off the login layout (iPhone and
        // iPad center the form but at different vertical offsets).
        let isPad = UIDevice.current.userInterfaceIdiom == .pad
        let (uy, py, sy) = isPad ? (0.30, 0.375, 0.445) : (0.25, 0.33, 0.395)
        let userField = app.textFields.firstMatch
        if userField.waitForExistence(timeout: 15) && userField.isHittable {
            userField.tap(); sleep(1)
            userField.typeText(username)
            let pw = app.secureTextFields.firstMatch
            if pw.waitForExistence(timeout: 3) && pw.isHittable {
                pw.tap(); sleep(1); pw.typeText(password)
            } else {
                tap(app, x: 0.5, y: py); sleep(1); app.typeText(password)
            }
        } else {
            tap(app, x: 0.5, y: uy); sleep(1); app.typeText(username)
            tap(app, x: 0.5, y: py); sleep(1); app.typeText(password)
        }
        let signIn = app.buttons.matching(NSPredicate(format: "label == 'Sign In'")).firstMatch
        if signIn.exists && signIn.isHittable { signIn.tap() } else { tap(app, x: 0.5, y: sy) }
        sleep(8)
        // first-run trust dialog, if any
        let okBtn = app.buttons.matching(NSPredicate(format: "label CONTAINS 'understand' OR label IN {'OK','Confirm','Got it','我知道了'}")).firstMatch
        if okBtn.waitForExistence(timeout: 5) { okBtn.tap(); sleep(2) }
        save("01-devices")

        // --- open the demo device session -----------------------------------
        let row = app.staticTexts.matching(NSPredicate(format: "label CONTAINS[c] 'demo'")).firstMatch
        if row.exists && row.isHittable {
            row.tap()
        } else {
            // device row sits right under the DEFAULT group header (~0.245 on
            // iPhone 17 Pro Max); center-tap the row, not its left edge
            tap(app, x: 0.5, y: 0.245)
        }
        sleep(4)
        // TOFU ceremony on first connect
        if !bootstrapCommit.isEmpty {
            let tofuField = app.textFields.matching(NSPredicate(format: "placeholderValue CONTAINS '0123'")).firstMatch
            if tofuField.waitForExistence(timeout: 6) {
                tofuField.tap(); sleep(1)
                tofuField.typeText(bootstrapCommit); sleep(1)
                let cont = app.buttons.matching(NSPredicate(format: "label == 'Continue' OR label == '继续'")).firstMatch
                if cont.exists { cont.tap() } else { tap(app, x: 0.5, y: 0.684) }
                sleep(12)
            }
        }
        sleep(6)
        save("02-terminal")
        // focus the terminal area before typing — typeText without keyboard
        // focus fails the whole test ("Neither element ... has keyboard focus")
        tap(app, x: 0.5, y: 0.45)
        sleep(2)
        app.typeText("ls -la\r")
        sleep(3)
        save("03-terminal-active")
    }
}
