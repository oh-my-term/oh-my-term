// The external-app patch for the generated `RustWebViewClient.kt` (issue
// #16 W5-10). Included by `build.rs` (which applies it) and by the lib tests
// (which exercise the exact same code) — the `pin_shape.rs` pattern. Plain
// comments, not doc comments: the file is pulled in with `include!` halfway
// into another file. Text in, text out; no crate dependencies.

/// Patch `RustWebViewClient.kt` so navigations to non-web custom schemes
/// (`lark://`, `mailto:`, `tel:`, …) launch the matching Android app via an
/// `ACTION_VIEW` intent instead of producing a "webpage not available" error.
///
/// This is what lets the Feishu OAuth login flow deep-link into the Lark app
/// for QR verification. The scheme list mirrors
/// `omtn_android::uri_scheme::INTERNAL_WEB_SCHEMES` — keep them in sync.
///
/// The Rust navigation policy decides FIRST (issue #16 W5-10).
/// `Rust.shouldOverride` returns true = cancel (wry negates the handler
/// result) and lets a non-web scheme through only while a sign-in is in
/// flight, so only then can a page-controlled navigation reach the
/// app-launch path. Before the fix any page content — sub-frames and
/// third-party content on the consent page included — could start
/// arbitrary installed apps at any time.
pub fn patch_external_app_launch(content: &mut String) {
    // Start from the wry template whatever an earlier build left behind: a
    // file patched with the pre-W5-10 order (app launch BEFORE the policy)
    // must never keep it.
    unpatch_external_app_launch(content);

    // codex r3-m P2: after unpatch removed whatever text it could claim,
    // ANY remaining declaration of the helper functions — at ANY indentation
    // — would collide with the helpers injected below and only fail the
    // Kotlin compile much later. Fail the build here instead.
    //
    // codex r3-n P2 (build): the check runs a Kotlin-lexical scan — comments
    // and string literals are skipped (a comment MENTIONING the function is
    // not a declaration), and whitespace between the `fun` keyword, the name
    // and the `(` is tolerated (`fun isAppLaunchScheme (…)` is a real
    // declaration that `contains("fun name(")` missed).
    for marker in ["isAppLaunchScheme", "launchExternalAppFor"] {
        if contains_function_declaration(content, marker) {
            panic!(
                "unexpected RustWebViewClient.kt layout: an unrecognized `{}` declaration survived the restore — patching would define it twice (re-generate gen/android or re-baseline the patch)",
                marker
            );
        }
    }

    // 1. Import `Intent` (anchor on the always-present Context import, which
    //    the SSL patch does not touch).
    if !content.contains("import android.content.Intent") {
        replace_exactly_once(
            content,
            "import android.content.Context\n",
            "import android.content.Context\nimport android.content.Intent\n",
            "'import android.content.Context' anchor",
        );
    }

    // 2. Policy first, then the app launch.
    replace_exactly_once(
        content,
        SHOULD_OVERRIDE_TEMPLATE,
        SHOULD_OVERRIDE_PATCHED,
        "shouldOverrideUrlLoading",
    );

    // 3. OAuth redirects to a custom protocol reach onReceivedError as
    //    ERR_CONNECTION_REFUSED (shouldInterceptRequest is not called for
    //    redirects). The pre-existing loadUrl() retry cannot load `lark://`
    //    and only re-triggers the error page. An app-scheme URL NEVER
    //    reaches that retry any more: the policy decides — a let-through
    //    URL starts the app, a REJECTED one ends the callback with no
    //    retry and no pendingUrlRedirect (issue #16 W5-10 codex r1: the
    //    old &&-chain fell through to the retry on a rejection).
    replace_exactly_once(
        content,
        ON_ERROR_TEMPLATE,
        ON_ERROR_PATCHED,
        "onReceivedError ERR_CONNECT branch",
    );

    // 4. Inject the helpers. Same insertion point as the SSL override: right
    //    before the first override of the class body (tauri 2.11 dropped the
    //    `companion object` block this used to anchor on).
    //    codex r3-m P2: `contains` only proved EXISTENCE — a doubled
    //    insertion point sailed through `replacen(…, 1)` with half the
    //    patch applied. The count must be exactly one before injecting.
    let anchor = "    override fun shouldInterceptRequest(\n";
    match content.matches(anchor).count() {
        0 => panic!("unexpected RustWebViewClient.kt layout: missing shouldInterceptRequest override"),
        1 => {}
        n => panic!(
            "unexpected RustWebViewClient.kt layout: expected exactly one shouldInterceptRequest insertion point, found {}",
            n
        ),
    }
    *content = content.replacen(anchor, &(HELPERS.to_owned() + anchor), 1);
}

/// codex r4 P2 (build): does `content` declare a function named `name` as a
/// DIRECT MEMBER of the `RustWebViewClient` class body? The helper this
/// patch injects is a class member, so a Kotlin `conflicting overloads`
/// error can only arise from a same-name declaration among the direct
/// members of the SAME class — a same-name function in a sibling or nested
/// class, at top level, or inside a template expression is legal Kotlin.
///
/// Full Kotlin lexical handling (supersedes the r3-n scanner, which lost
/// its position at char literals and scanned the whole file):
/// - line comments, block comments (Kotlin NESTS them: `/* /* */ */`),
///   KDoc;
/// - plain strings with escapes, raw `"""` strings without, and `${…}`
///   template expressions of BOTH (the expression is real Kotlin code:
///   nested strings, comments, braces);
/// - char literals (`'"'`, `'\''`, `'"'` — the r3-n scanner left its
///   string state at the embedded quote and could both miss a real
///   conflict and misfire on legal code);
/// - backtick identifiers: `` fun `isAppLaunchScheme`(…) `` is a real
///   declaration, `` x.`isAppLaunchScheme`(…) `` is a call, and `` `fun` ``
///   is an ordinary identifier that never starts one.
///
/// Declarations are recognized only at class-body depth 1: local functions
/// (depth ≥ 2) and members of nested classes are not direct members, and a
/// `fun <T> name(…)` generic parameter list is tolerated between `fun` and
/// the name, as are whitespace and comments.
fn contains_function_declaration(content: &str, name: &str) -> bool {
    const TARGET_CLASS: &str = "RustWebViewClient";
    let chars: Vec<char> = content.chars().collect();
    let n = chars.len();

    #[derive(Clone, Copy, PartialEq)]
    enum StrKind {
        Plain,
        Raw,
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Where {
        Code,
        LineComment,
        BlockComment,
        Str(StrKind),
        CharLiteral,
    }
    let mut state = Where::Code;
    let mut block_depth = 0usize;
    // codex r5 (发现 5e): EVERY template level keeps its own brace balance —
    // a nested `${…}` inside an outer template expression used to reset the
    // single counter and lose the outer depth (valid files got rejected).
    let mut template_stack: Vec<(StrKind, i32)> = Vec::new();
    let mut template_braces = 0i32;

    // Class head/body tracking.
    let mut saw_class_word = false; // the `class` keyword was seen
    let mut in_target_head = false; // `class RustWebViewClient` seen, `{` not yet
    // codex r5 (发现 5a): the constructor parameter list's paren depth and the
    // brace balance of default-value lambdas INSIDE it — `callback: () -> Unit
    // = {}` must not open the class body.
    let mut head_parens = 0i32;
    let mut head_brace = 0i32;
    let mut in_class = false;
    let mut depth = 0usize;

    // Declaration recognition state (only in class body at depth 1).
    let mut expect_name = false; // `fun` seen, name not yet read
    let mut generic_angle = 0i32; // `fun <T> name` — angle balance while pending
    // Pending word accumulation.
    let mut word_start: Option<usize> = None;
    let mut word_backticked = false;

    // Judge a completed word. Returns true when it completes a declaration.
    // `after` = position right after the word (for the name→paren lookahead).
    #[allow(clippy::too_many_arguments)]
    fn judge_word(
        word: &str,
        backticked: bool,
        name: &str,
        expect_name: &mut bool,
        generic_angle: &mut i32,
        in_class: bool,
        depth: usize,
        in_template: bool,
        chars: &[char],
        after: usize,
    ) -> bool {
        let member_scope = in_class && depth == 1 && !in_template;
        if member_scope && *expect_name && *generic_angle == 0 {
            if word == name {
                // Whitespace AND comments are tolerated before the paren.
                let n = chars.len();
                let mut j = after;
                loop {
                    while j < n && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j + 1 < n && chars[j] == '/' && chars[j + 1] == '/' {
                        while j < n && chars[j] != '\n' {
                            j += 1;
                        }
                        continue;
                    }
                    if j + 1 < n && chars[j] == '/' && chars[j + 1] == '*' {
                        let mut lvl = 1usize;
                        j += 2;
                        while j < n && lvl > 0 {
                            if j + 1 < n && chars[j] == '/' && chars[j + 1] == '*' {
                                lvl += 1;
                                j += 2;
                            } else if j + 1 < n && chars[j] == '*' && chars[j + 1] == '/' {
                                lvl -= 1;
                                j += 2;
                            } else {
                                j += 1;
                            }
                        }
                        continue;
                    }
                    break;
                }
                if j < n && chars[j] == '(' {
                    return true;
                }
            }
            // Any other word (or no paren after the name) breaks the pending
            // `fun`; the word itself is re-checked for `fun` below.
            *expect_name = false;
        }
        if member_scope && !backticked && word == "fun" {
            *expect_name = true;
            *generic_angle = 0;
        }
        false
    }

    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        match state {
            Where::LineComment => {
                if c == '\n' {
                    state = Where::Code;
                }
                i += 1;
            }
            Where::BlockComment => {
                if c == '/' && i + 1 < n && chars[i + 1] == '*' {
                    block_depth += 1;
                    i += 2;
                } else if c == '*' && i + 1 < n && chars[i + 1] == '/' {
                    block_depth = block_depth.saturating_sub(1);
                    i += 2;
                    if block_depth == 0 {
                        state = Where::Code;
                    }
                } else {
                    i += 1;
                }
            }
            Where::CharLiteral => {
                if c == '\\' {
                    i += 2;
                } else if c == '\'' {
                    state = Where::Code;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            Where::Str(kind) => {
                if c == '\\' && kind == StrKind::Plain {
                    i += 2;
                } else if c == '$' && i + 1 < n && chars[i + 1] == '{' {
                    template_stack.push((kind, template_braces));
                    template_braces = 1;
                    state = Where::Code;
                    i += 2;
                } else if c == '"' {
                    if kind == StrKind::Raw {
                        // codex r5 (发现 5b): count the WHOLE consecutive
                        // quote run. Kotlin lexes a run of >= 3 quotes at the
                        // tail as (run-3) content quotes plus the """
                        // terminator — verified against kotlinc: `val q =
                        // """a""""` compiles (value `a"`). The old code ate
                        // only three quotes and let the fourth reopen a plain
                        // string that swallowed the real declaration.
                        let mut run = 0usize;
                        let mut j = i;
                        while j < n && chars[j] == '"' {
                            run += 1;
                            j += 1;
                        }
                        if run >= 3 {
                            state = Where::Code;
                        }
                        i = j;
                    } else {
                        state = Where::Code;
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            Where::Code => {
                // Comments never break a pending `fun name` lookahead — but a
                // comment glued directly onto the pending word (`fun/* c */
                // name`) used to swallow the comment INTO the word and kill
                // the pending `fun`. Flush the word before entering the
                // comment (codex r5 发现 5c); the lookahead after the name
                // skips comments by itself.
                if c == '/' && i + 1 < n && chars[i + 1] == '/' {
                    if let Some(start) = word_start.take() {
                        let plain: String = chars[start..i].iter().collect();
                        if judge_word(
                            &plain,
                            word_backticked,
                            name,
                            &mut expect_name,
                            &mut generic_angle,
                            in_class,
                            depth,
                            !template_stack.is_empty(),
                            &chars,
                            i,
                        ) {
                            return true;
                        }
                    }
                    state = Where::LineComment;
                    i += 2;
                    continue;
                }
                if c == '/' && i + 1 < n && chars[i + 1] == '*' {
                    if let Some(start) = word_start.take() {
                        let plain: String = chars[start..i].iter().collect();
                        if judge_word(
                            &plain,
                            word_backticked,
                            name,
                            &mut expect_name,
                            &mut generic_angle,
                            in_class,
                            depth,
                            !template_stack.is_empty(),
                            &chars,
                            i,
                        ) {
                            return true;
                        }
                    }
                    state = Where::BlockComment;
                    block_depth = 1;
                    i += 2;
                    continue;
                }
                // Strings / char literals.
                if c == '"'
                    && i + 2 < n
                    && chars[i + 1] == '"'
                    && chars[i + 2] == '"'
                {
                    state = Where::Str(StrKind::Raw);
                    i += 3;
                    continue;
                }
                if c == '"' {
                    state = Where::Str(StrKind::Plain);
                    i += 1;
                    continue;
                }
                if c == '\'' {
                    state = Where::CharLiteral;
                    i += 1;
                    continue;
                }
                if c == '`' {
                    // Flush any pending plain word first (`` x`foo` ``), then
                    // treat the backticked span as ONE word, verbatim.
                    if let Some(start) = word_start.take() {
                        let plain: String = chars[start..i].iter().collect();
                        if judge_word(
                            &plain,
                            false,
                            name,
                            &mut expect_name,
                            &mut generic_angle,
                            in_class,
                            depth,
                            !template_stack.is_empty(),
                            &chars,
                            i,
                        ) {
                            return true;
                        }
                    }
                    let start = i + 1;
                    let mut j = start;
                    while j < n && chars[j] != '`' && chars[j] != '\n' {
                        j += 1;
                    }
                    let word: String = chars[start..j.min(n)].iter().collect();
                    if judge_word(
                        &word,
                        true,
                        name,
                        &mut expect_name,
                        &mut generic_angle,
                        in_class,
                        depth,
                        !template_stack.is_empty(),
                        &chars,
                        j + 1,
                    ) {
                        return true;
                    }
                    i = (j + 1).min(n);
                    continue;
                }
                // Inside a template expression only the brace balance is
                // structural (strings/comments inside are handled above when
                // the state switches back into them). Each level restores its
                // own saved balance on close.
                if !template_stack.is_empty() {
                    if c == '{' {
                        template_braces += 1;
                    } else if c == '}' {
                        template_braces -= 1;
                        if template_braces <= 0 {
                            let (kind, saved) =
                                template_stack.pop().expect("template stack");
                            template_braces = saved;
                            state = Where::Str(kind);
                        }
                    }
                    i += 1;
                    continue;
                }
                // Word accumulation.
                if is_ident_start(c) {
                    if word_start.is_none() {
                        word_start = Some(i);
                        word_backticked = false;
                    }
                    i += 1;
                    continue;
                }
                if let Some(start) = word_start.take() {
                    let word: String = chars[start..i].iter().collect();
                    // Class-head tracking rides on the word stream.
                    if saw_class_word {
                        if word == TARGET_CLASS {
                            in_target_head = true;
                        }
                        saw_class_word = false;
                    } else if word == "class" {
                        saw_class_word = true;
                    }
                    if judge_word(
                        &word,
                        word_backticked,
                        name,
                        &mut expect_name,
                        &mut generic_angle,
                        in_class,
                        depth,
                        false,
                        &chars,
                        i,
                    ) {
                        return true;
                    }
                }
                // Structural tokens of the class head and body. Inside the
                // constructor parameter list every brace belongs to a
                // default-value expression (a lambda body) — track it so its
                // `{`/`}` never open/close the class body (codex r5 发现 5a:
                // `class RustWebViewClient(context: Context, callback: () ->
                // Unit = {}) : … {` used to take the lambda's `{` as the body
                // and bail at the lambda's `}`).
                if in_target_head {
                    if c == '(' {
                        head_parens += 1;
                    } else if c == ')' {
                        head_parens = (head_parens - 1).max(0);
                    } else if c == '{' {
                        if head_parens > 0 {
                            head_brace += 1;
                        } else if head_brace == 0 {
                            in_class = true;
                            in_target_head = false;
                            depth = 1;
                            i += 1;
                            continue;
                        } else {
                            head_brace += 1;
                        }
                    } else if c == '}' {
                        head_brace = (head_brace - 1).max(0);
                    }
                    i += 1;
                    continue;
                }
                if in_class {
                    if c == '{' {
                        depth += 1;
                        i += 1;
                        continue;
                    }
                    if c == '}' {
                        depth = depth.saturating_sub(1);
                        i += 1;
                        if depth == 0 {
                            // The whole direct-member range is behind us.
                            return false;
                        }
                        continue;
                    }
                }
                // A generic parameter list between `fun` and the name.
                if expect_name && generic_angle == 0 && c == '<' {
                    generic_angle = 1;
                    i += 1;
                    continue;
                }
                if expect_name && generic_angle > 0 {
                    if c == '<' {
                        generic_angle += 1;
                    } else if c == '>' {
                        generic_angle -= 1;
                    }
                    i += 1;
                    continue;
                }
                if c.is_whitespace() {
                    i += 1;
                    continue;
                }
                // Any other token breaks a pending `fun` (a declaration needs
                // `fun <name>` back to back, modulo generics).
                if expect_name && generic_angle == 0 {
                    expect_name = false;
                }
                i += 1;
            }
        }
    }
    false
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

/// `String::replace` swaps EVERY occurrence — a doubled template anchor
/// would be silently patched (or restored) twice and hide a broken layout.
/// Every replacement of this patch therefore hits exactly once; the
/// 0-occurrence message keeps the historical wording the tests pin (codex
/// r1).
fn replace_exactly_once(content: &mut String, from: &str, to: &str, what: &str) {
    match content.matches(from).count() {
        0 => panic!(
            "unexpected RustWebViewClient.kt layout: missing expected {} body",
            what
        ),
        1 => *content = content.replacen(from, to, 1),
        n => panic!(
            "unexpected RustWebViewClient.kt layout: expected exactly one {} body, found {}",
            what, n
        ),
    }
}

/// The inverse of [`replace_exactly_once`] for the unpatch step: 0
/// occurrences is fine (already the template), exactly 1 is restored, more
/// is a broken layout.
fn restore_exactly_once(content: &mut String, patched: &str, template: &str, what: &str) {
    match content.matches(patched).count() {
        0 => {}
        1 => *content = content.replacen(patched, template, 1),
        n => panic!(
            "unexpected RustWebViewClient.kt layout: expected exactly one {} body, found {}",
            what, n
        ),
    }
}

/// Undo the external-app patch of ANY earlier build of this crate — the
/// pre-W5-10 order, the codex-r1 predecessor, and the current bodies — so
/// that the patch always starts from the wry template. Every removal is by
/// EXACT text (the verbatim block one of our builds inserted); unknown
/// text in the helper region fails the build loudly instead of being
/// silently deleted together with the patch (codex r1). No-op on a
/// pristine template.
fn unpatch_external_app_launch(content: &mut String) {
    for patched in [SHOULD_OVERRIDE_PATCHED, SHOULD_OVERRIDE_PATCHED_PRE_W5_10] {
        restore_exactly_once(content, patched, SHOULD_OVERRIDE_TEMPLATE, "shouldOverrideUrlLoading");
    }
    for patched in [
        ON_ERROR_PATCHED,
        ON_ERROR_PATCHED_PRE_W5_10_R2,
        ON_ERROR_PATCHED_PRE_W5_10,
    ] {
        restore_exactly_once(content, patched, ON_ERROR_TEMPLATE, "onReceivedError ERR_CONNECT branch");
    }
    // The helper block was inserted verbatim right before the first
    // shouldInterceptRequest override — remove exactly the text one of our
    // builds inserted, never a range (a range delete ate any third-party
    // text sitting between the helpers and the anchor).
    // codex r3-m P2: the per-generation counts are not enough — a file with
    // the COMPLETE helpers of two different generations matches once each
    // and the old loop deleted them together. Count across generations
    // first: at most one block total may be present.
    let mut present: Option<&'static str> = None;
    for (gen, helpers) in [
        ("current", HELPERS),
        ("pre-W5-10-r2", HELPERS_PRE_W5_10_R2),
        ("pre-W5-10", HELPERS_PRE_W5_10),
    ] {
        match content.matches(helpers).count() {
            0 => {}
            1 => {
                if present.is_some() {
                    panic!(
                        "unexpected RustWebViewClient.kt layout: helper blocks from two different generations of this patch are present — re-generate gen/android so exactly one remains"
                    );
                }
                present = Some(helpers);
            }
            n => panic!(
                "unexpected RustWebViewClient.kt layout: expected at most one external-app helper block of the {} generation, found {}",
                gen, n
            ),
        }
    }
    let mut removed = false;
    if let Some(helpers) = present {
        *content = content.replacen(helpers, "", 1);
        removed = true;
    }
    if !removed {
        // codex r4 P2 (build): the fallback rides the same lexical scan as
        // the main check — a REAL member declaration of either helper that
        // none of our generations claims is unknown text in the helper
        // region (panic, never a silent delete). A comment or string merely
        // mentioning the name is not a declaration and never fires this.
        for marker in ["isAppLaunchScheme", "launchExternalAppFor"] {
            if contains_function_declaration(content, marker) {
                panic!(
                    "unexpected RustWebViewClient.kt layout: unrecognized text in the external-app helper region — refusing to delete an unknown change (re-generate gen/android or re-baseline the patch)"
                );
            }
        }
    }
}

/// The wry template body (`RustWebViewClient.shouldOverrideUrlLoading`).
pub const SHOULD_OVERRIDE_TEMPLATE: &str = r#"    override fun shouldOverrideUrlLoading(
        view: WebView,
        request: WebResourceRequest
    ): Boolean {
        return Rust.shouldOverride((view as RustWebView).id, request.url.toString())
    }
"#;

/// Issue #16 W5-10: the policy decides; only a navigation it lets through
/// may launch an app.
pub const SHOULD_OVERRIDE_PATCHED: &str = r#"    override fun shouldOverrideUrlLoading(
        view: WebView,
        request: WebResourceRequest
    ): Boolean {
        val url = request.url.toString()
        // The Rust navigation policy decides first (issue #16 W5-10): a
        // navigation it cancels must not launch an app either. Custom app
        // schemes (lark:, mailto:, ...) only pass it while a sign-in is in
        // flight — only then do they reach the app-launch path.
        if (Rust.shouldOverride((view as RustWebView).id, url)) {
            return true
        }
        return launchExternalAppFor(view, url)
    }
"#;

/// The order before issue #16 W5-10 (app launch, then the policy). Kept
/// only so a stale generated file can be brought back to the template.
pub const SHOULD_OVERRIDE_PATCHED_PRE_W5_10: &str = r#"    override fun shouldOverrideUrlLoading(
        view: WebView,
        request: WebResourceRequest
    ): Boolean {
        val url = request.url.toString()
        if (launchExternalAppFor(view, url)) {
            return true
        }
        return Rust.shouldOverride((view as RustWebView).id, url)
    }
"#;

/// The wry template: head of the `onReceivedError` ERR_CONNECT branch.
pub const ON_ERROR_TEMPLATE: &str = r#"        if (error.errorCode == ERROR_CONNECT && request.isForMainFrame && request.url != lastInterceptedUrl) {
            // prevent the default error page from showing
"#;

/// codex r1: the app-scheme handling is its own block that ALWAYS ends the
/// callback — a let-through URL launches the app, a REJECTED one is not
/// retried. The loadUrl()/pendingUrlRedirect reconnect below the block is
/// wry's mechanism for plain web URLs and stays out of reach of app
/// schemes.
pub const ON_ERROR_PATCHED: &str = r#"        if (error.errorCode == ERROR_CONNECT && request.isForMainFrame && request.url != lastInterceptedUrl) {
            val errorUrl = request.url.toString()
            // Custom app-launch schemes (lark:, mailto:, ...) cannot be
            // loaded as a page and land here after an OAuth redirect. They
            // must NEVER reach the loadUrl() retry below: the retry would
            // just re-trigger the error, and a URL the Rust navigation
            // policy rejected must not be attempted again at all (issue
            // #16 W5-10). The policy decides: a let-through URL starts the
            // matching app, a rejected one ends the callback — no retry
            // and no pendingUrlRedirect either way.
            if (isAppLaunchScheme(errorUrl)) {
                if (!Rust.shouldOverride((view as RustWebView).id, errorUrl)) {
                    launchExternalAppFor(view, errorUrl)
                }
                return
            }
            // prevent the default error page from showing
"#;

/// The codex-r1 predecessor of [`ON_ERROR_PATCHED`] (the &&-chain that fell
/// through to the loadUrl() retry on a policy rejection). Kept only so a
/// stale generated file can be brought back to the template.
pub const ON_ERROR_PATCHED_PRE_W5_10_R2: &str = r#"        if (error.errorCode == ERROR_CONNECT && request.isForMainFrame && request.url != lastInterceptedUrl) {
            val errorUrl = request.url.toString()
            // Custom app-launch schemes (lark:, mailto:, ...) cannot be
            // loaded as a page and land here after an OAuth redirect. Hand
            // them to the matching app — only when the Rust navigation
            // policy lets this URL through (issue #16 W5-10).
            if (isAppLaunchScheme(errorUrl) &&
                !Rust.shouldOverride((view as RustWebView).id, errorUrl) &&
                launchExternalAppFor(view, errorUrl)
            ) {
                return
            }
            // prevent the default error page from showing
"#;

/// The pre-W5-10 version (no policy check at all).
pub const ON_ERROR_PATCHED_PRE_W5_10: &str = r#"        if (error.errorCode == ERROR_CONNECT && request.isForMainFrame && request.url != lastInterceptedUrl) {
            val errorUrl = request.url.toString()
            // Custom app-launch schemes (lark://, mailto:, ...) cannot be
            // loaded as a page and land here after an OAuth redirect. Hand
            // them to the matching app instead of the loadUrl() retry below.
            if (launchExternalAppFor(view, errorUrl)) {
                return
            }
            // prevent the default error page from showing
"#;

/// The helpers injected before the first class-body override. The scheme
/// list mirrors `omtn_android::uri_scheme::INTERNAL_WEB_SCHEMES` verbatim
/// (AGENTS.md: sync by hand) — `tauri` is the local bundle origin
/// (`tauri://localhost`), which the navigation policy lets through WITHOUT
/// a sign-in; treating it as app-launch would make the shell ACTION_VIEW
/// its own address (codex r1).
pub const HELPERS: &str = r#"

    private fun isAppLaunchScheme(url: String): Boolean {
        // Web-internal schemes stay in the WebView; everything else (lark:,
        // mailto:, tel:, weixin:, intent:, ...) goes to the matching app.
        // Mirrors omtn_android::uri_scheme::INTERNAL_WEB_SCHEMES.
        val scheme = Uri.parse(url).scheme ?: return false
        val s = scheme.lowercase()
        return !(s == "http" || s == "https" || s == "ws" || s == "wss" ||
            s == "data" || s == "blob" || s == "about" || s == "javascript" ||
            s == "ftp" || s == "file" || s == "omt-web" || s == "omt-media" || s == "tauri")
    }

    private fun launchExternalAppFor(view: WebView, url: String): Boolean {
        if (!isAppLaunchScheme(url)) return false
        val ctx = view.context.applicationContext ?: return false
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return try {
            ctx.startActivity(intent)
            true
        } catch (e: Exception) {
            // No app registered for this scheme; let the WebView surface its
            // usual error instead of swallowing the navigation silently.
            false
        }
    }

"#;

/// The codex-r1 predecessor of [`HELPERS`] (same two functions, before the
/// local `tauri` scheme joined the internal list).
pub const HELPERS_PRE_W5_10_R2: &str = r#"
    private fun isAppLaunchScheme(url: String): Boolean {
        // Web-internal schemes stay in the WebView; everything else (lark:,
        // mailto:, tel:, weixin:, intent:, ...) goes to the matching app.
        // Mirrors omtn_android::uri_scheme::INTERNAL_WEB_SCHEMES.
        val scheme = Uri.parse(url).scheme ?: return false
        val s = scheme.lowercase()
        return !(s == "http" || s == "https" || s == "ws" || s == "wss" ||
            s == "data" || s == "blob" || s == "about" || s == "javascript" ||
            s == "ftp" || s == "file" || s == "omt-web")
    }

    private fun launchExternalAppFor(view: WebView, url: String): Boolean {
        if (!isAppLaunchScheme(url)) return false
        val ctx = view.context.applicationContext ?: return false
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return try {
            ctx.startActivity(intent)
            true
        } catch (e: Exception) {
            // No app registered for this scheme; let the WebView surface its
            // usual error instead of swallowing the navigation silently.
            false
        }
    }

"#;

/// The pre-W5-10 single-function helper (baseline build script, eea9fc5) —
/// extracted verbatim from `git show eea9fc5:crates/omtn-android/build.rs`.
pub const HELPERS_PRE_W5_10: &str = r#"
    private fun launchExternalAppFor(view: WebView, url: String): Boolean {
        val scheme = Uri.parse(url).scheme ?: return false
        // Web-internal schemes stay in the WebView; everything else (lark:,
        // mailto:, tel:, weixin:, intent:, ...) is forwarded to the matching
        // app. Mirrors omtn_android::uri_scheme::INTERNAL_WEB_SCHEMES.
        val s = scheme.lowercase()
        if (s == "http" || s == "https" || s == "ws" || s == "wss" ||
            s == "data" || s == "blob" || s == "about" || s == "javascript" ||
            s == "ftp" || s == "file" || s == "omt-web"
        ) {
            return false
        }
        val ctx = view.context.applicationContext ?: return false
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return try {
            ctx.startActivity(intent)
            true
        } catch (e: Exception) {
            // No app registered for this scheme; let the WebView surface its
            // usual error instead of swallowing the navigation silently.
            false
        }
    }

"#;

/// The wry 0.57 `shouldInterceptRequest` response-headers block where we hook
/// the `omt-media://` pre-sliced 206 `InputStream` adapter.
pub const MEDIA_RANGE_HOOK_TEMPLATE: &str = r#"            if (response != null) {
                if (response.responseHeaders != null) {
                    response.responseHeaders["Cache-Control"] = "no-store"
                } else {
                    response.responseHeaders = mapOf("Cache-Control" to "no-store")
                }
            }
"#;

/// Patched `shouldInterceptRequest` block: wrap `206 Partial Content` streams
/// served by `omt-media.localhost` so Chromium's `AndroidStreamReaderURLLoader`
/// does not reject or double-skip already-sliced `ByteArrayInputStream` bodies.
pub const MEDIA_RANGE_HOOK_PATCHED: &str = r#"            if (response != null) {
                if (response.responseHeaders != null) {
                    response.responseHeaders["Cache-Control"] = "no-store"
                } else {
                    response.responseHeaders = mapOf("Cache-Control" to "no-store")
                }
                wrapPreSlicedMediaRangeResponse(request, response)
            }
"#;

/// Helper class and function injected into `RustWebViewClient.kt` for
/// `omt-media://` HTTP Range responses on Android WebView.
///
/// Chromium's `AndroidStreamReaderURLLoader::OnInputStreamOpened` calls
/// `InputStreamReader::Seek(byte_range)` on every `shouldInterceptRequest`
/// response that carried a `Range` request header:
/// 1. `VerifyRequestedRange` calls `InputStream.available()` and checks
///    `byte_range.ComputeBounds(size)` — failing with
///    `ERR_REQUEST_RANGE_NOT_SATISFIABLE` (`net::ERR_FAILED`) whenever
///    `range.start >= slice.len()` (e.g., any request past the first 1 MiB
///    chunk or seeking to an MP4 `moov` atom near EOF).
/// 2. `SkipToRequestedRange` calls `InputStream.skip(range.start)` —
///    silently discarding the first `range.start` bytes of an already-sliced
///    `ByteArrayInputStream` whenever `0 < range.start < slice.len()`.
/// 3. `HeadersComplete` derives `Content-Length` from `VerifyRequestedRange`'s
///    computed byte count (`last - first + 1`) because `wry` strips Rust's
///    `Content-Length` header.
///
/// Reporting `virtualPrefix + delegate.available()` from `available()` and
/// absorbing `virtualPrefix` inside `skip()` makes Chromium compute the exact
/// slice length for `Content-Length` while leaving `delegate` untouched at
/// offset 0 for `ReadRawData`.
pub const MEDIA_RANGE_HELPERS: &str = r#"
    private class PreSlicedRangeInputStream(
        private val delegate: java.io.InputStream,
        private var virtualPrefix: Long,
    ) : java.io.InputStream() {
        override fun available(): Int {
            val total = virtualPrefix + delegate.available().toLong()
            return when {
                total <= 0L -> 0
                total > Int.MAX_VALUE.toLong() -> Int.MAX_VALUE
                else -> total.toInt()
            }
        }

        override fun skip(n: Long): Long {
            if (n <= 0L) return 0L
            if (virtualPrefix > 0L) {
                val take = minOf(n, virtualPrefix)
                virtualPrefix -= take
                return take
            }
            return delegate.skip(n)
        }

        override fun read(): Int = delegate.read()

        override fun read(b: ByteArray, off: Int, len: Int): Int = delegate.read(b, off, len)

        override fun close() = delegate.close()
    }

    private fun wrapPreSlicedMediaRangeResponse(
        request: WebResourceRequest,
        response: WebResourceResponse
    ) {
        if (response.statusCode != 206) return
        val host = request.url?.host?.lowercase() ?: ""
        val scheme = request.url?.scheme?.lowercase() ?: ""
        if (host != "omt-media.localhost" && scheme != "omt-media") return
        val data = response.data ?: return
        val contentRange = response.responseHeaders
            ?.entries
            ?.firstOrNull { it.key.equals("content-range", ignoreCase = true) }
            ?.value
            ?: return
        val trimmed = contentRange.trim()
        if (!trimmed.startsWith("bytes ", ignoreCase = true)) return
        val rangePart = trimmed.substring(6).trimStart()
        val dashIdx = rangePart.indexOf('-')
        if (dashIdx <= 0) return
        val start = rangePart.substring(0, dashIdx).toLongOrNull() ?: return
        if (start <= 0L) return
        response.data = PreSlicedRangeInputStream(data, start)
    }

"#;

/// Patch `RustWebViewClient.kt` so pre-sliced `206 Partial Content` streams
/// served by `omt-media.localhost` work with Android WebView's
/// `AndroidStreamReaderURLLoader` without double-skipping or range rejection.
/// Idempotent across repeated builds.
pub fn patch_media_range_stream(content: &mut String) {
    if content.contains(MEDIA_RANGE_HOOK_PATCHED) {
        // Already hooked; ensure helpers are present once.
        if !content.contains(MEDIA_RANGE_HELPERS) {
            let anchor = "    override fun shouldOverrideUrlLoading(\n";
            match content.matches(anchor).count() {
                0 => panic!("unexpected RustWebViewClient.kt layout: missing shouldOverrideUrlLoading override"),
                1 => {}
                n => panic!(
                    "unexpected RustWebViewClient.kt layout: expected exactly one shouldOverrideUrlLoading anchor, found {}",
                    n
                ),
            }
            *content = content.replacen(anchor, &(MEDIA_RANGE_HELPERS.to_owned() + anchor), 1);
        }
        return;
    }

    replace_exactly_once(
        content,
        MEDIA_RANGE_HOOK_TEMPLATE,
        MEDIA_RANGE_HOOK_PATCHED,
        "shouldInterceptRequest response block",
    );

    if !content.contains(MEDIA_RANGE_HELPERS) {
        let anchor = "    override fun shouldOverrideUrlLoading(\n";
        match content.matches(anchor).count() {
            0 => panic!("unexpected RustWebViewClient.kt layout: missing shouldOverrideUrlLoading override"),
            1 => {}
            n => panic!(
                "unexpected RustWebViewClient.kt layout: expected exactly one shouldOverrideUrlLoading anchor, found {}",
                n
            ),
        }
        *content = content.replacen(anchor, &(MEDIA_RANGE_HELPERS.to_owned() + anchor), 1);
    }
}

