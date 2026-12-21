import XCTest

/// omtn-ios iPad simulator smoke rig (opt-in, run from a macOS host with a
/// bootstrapped Xcode project — see docs/guides/omtn-ios-build.md).
///
/// AX queries where WKWebView exposes them, normalized coordinates as
/// fallback (measured on iPad Pro 13" screenshots). Stateless across runs:
/// logs in only when the login form is up, confirms enrollment dialogs only
/// when they appear. Credentials and the device bootstrap commit come from
/// the process environment so no private values live in the repo:
///   OMT_IOS_USER / OMT_IOS_PASS          — omts test account
///   OMT_IOS_BOOTSTRAP_COMMIT             — target device bootstrap commit (TOFU)
///
/// Known tooling limit (Xcode 26 sim): synthetic coordinate presses do not
/// reach the WKWebView DOM as touch sequences, so the long-press selection
/// overlay cannot be driven from here — verify that step on a real device.
final class SmokeUITests: XCTestCase {

    private let username = ProcessInfo.processInfo.environment["OMT_IOS_USER"] ?? ""
    private let password = ProcessInfo.processInfo.environment["OMT_IOS_PASS"] ?? ""
    private let bootstrapCommit = ProcessInfo.processInfo.environment["OMT_IOS_BOOTSTRAP_COMMIT"] ?? ""

    private func attach(name: String) {
        let shot = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    private func tap(_ app: XCUIApplication, x: CGFloat, y: CGFloat) {
        app.windows.firstMatch.coordinate(withNormalizedOffset: CGVector(dx: x, dy: y)).tap()
    }

    func testIpadPortraitLandscapeFullFlow() {
        let app = XCUIApplication()
        app.launch()

        // --- 1. login (only when the form is up) ---------------------------
        let userField = app.textFields.firstMatch
        let needLogin = userField.waitForExistence(timeout: 15) && userField.isHittable
        attach(name: "01-start")
        if needLogin {
            if !username.isEmpty && !password.isEmpty {
                userField.tap()
                sleep(1)
                userField.typeText(username)
                let pw = app.secureTextFields.firstMatch
                XCTAssertTrue(pw.waitForExistence(timeout: 5), "no password field")
                pw.tap()
                sleep(1)
                pw.typeText(password)
            }
            let signIn = app.buttons.matching(NSPredicate(format: "label == 'Sign In'")).firstMatch
            if signIn.exists {
                signIn.tap()
            } else {
                tap(app, x: 0.5, y: 0.355)
            }
        }
        sleep(6)
        attach(name: "02-after-login")

        // --- 2. first-run trust dialog (only when it appears) --------------
        let okBtn = app.buttons.matching(NSPredicate(format: "label CONTAINS 'understand' OR label IN {'OK','Confirm','Got it'}")).firstMatch
        if okBtn.waitForExistence(timeout: 5) {
            okBtn.tap()
            sleep(2)
            attach(name: "02b-trust-confirmed")
        }

        // --- 3. open first session ----------------------------------------
        let row = app.staticTexts.matching(NSPredicate(format: "label CONTAINS[c] 'repro' OR label CONTAINS[c] 'ui-flow'")).firstMatch
        if row.exists {
            row.tap()
        } else {
            tap(app, x: 0.25, y: 0.22)
        }
        sleep(8)
        attach(name: "03-session-opened")

        // --- 3b. TOFU ceremony (fires on first connect of this client) -----
        if !bootstrapCommit.isEmpty {
            let tofuField = app.textFields.matching(NSPredicate(format: "placeholderValue CONTAINS '0123456789'")).firstMatch
            if tofuField.waitForExistence(timeout: 6) {
                tofuField.tap()
                sleep(1)
                tofuField.typeText(bootstrapCommit)
                sleep(1)
                let cont = app.buttons.matching(NSPredicate(format: "label == 'Continue'")).firstMatch
                if cont.exists {
                    cont.tap()
                } else {
                    tap(app, x: 0.5, y: 0.684)
                }
                sleep(12)
                attach(name: "03b-tofu-confirmed")
            }
        }

        // --- 4. terminal alive (portrait) ----------------------------------
        XCTAssertTrue(app.exists, "app died before rotation")
        sleep(2)

        // --- 5. landscape --------------------------------------------------
        XCUIDevice.shared.orientation = .landscapeLeft
        sleep(6)
        attach(name: "05-landscape")
        XCTAssertTrue(app.exists, "app died in landscape")

        // --- 6. back to portrait -------------------------------------------
        XCUIDevice.shared.orientation = .portrait
        sleep(6)
        attach(name: "07-portrait-again")
        XCTAssertTrue(app.exists, "app dead after rotations")
    }
}
