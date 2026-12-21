#!/usr/bin/env python3
"""Every nginx block that proxies to omts must set `X-Real-IP` itself.

omts takes the client address from `X-Real-IP` whenever `OMT_TRUST_PROXY=true`
(rate-limit buckets, the /metrics allowlist, the OAuth poll network pin).
nginx forwards request headers it does not know as they are, so a block with
`proxy_pass` and no `proxy_set_header X-Real-IP` hands omts whatever the
client sent — anyone picks their own address (issue #16 W7-01).

`proxy_set_header` is inherited from the enclosing block ONLY when the block
defines none of its own: one `proxy_set_header Host …` inside a location is
enough to drop the server-level `X-Real-IP`. This script parses the block
structure and checks the effective set, so both shapes are caught — no header
anywhere, and a header shadowed by a nested block.

The value matters as much as the name. It must be exactly `$remote_addr`
(quotes and `${remote_addr}` are the same to nginx), as every example in
this repo and docs/deploy-omts-single-node.md says: `$http_x_real_ip` is
the client's own word, an empty string makes nginx drop the header, and two
definitions in one block are a conflict. A deployment that restores the
address another way opts out per block.

Usage: check-nginx-real-ip.py <conf> [<conf> ...]
Exit 1 on the first file with an offending block. `include` is not followed:
a file that uses it is rejected (extend this script instead of guessing).
A block may opt out with a comment line starting `real-ip-check: exempt`
inside it (say why); opt-outs are listed in the output.
`--self-test` pins the checker's own behaviour.
"""

import re
import sys

# Blocks whose content is data, not directives: a `map` key may well read
# `proxy_pass upgrade;`, a `types` block names mime types.
DATA_BLOCKS = {"map", "geo", "types", "charset_map"}


class Directive:
    def __init__(self, args):
        self.args = args          # list of str; args[0] is the name
        self.block = None         # Block or None


class Block:
    def __init__(self, args, parent):
        self.args = args          # e.g. ["location", "~", "^/omt/api/"]
        self.parent = parent
        self.items = []           # Directive / str (exempt marker)

    def describe(self):
        path = []
        node = self
        while node is not None and node.args:
            path.append(" ".join(node.args))
            node = node.parent
        return " > ".join(reversed(path)) or "<top level>"


_ESCAPES = {'"': '"', "'": "'", "\\": "\\", "t": "\t", "r": "\r", "n": "\n"}


def unquote(text):
    """The value of one quoted token, the way nginx reads it: a backslash
    before `"`, `'`, `\\`, `t`, `r`, `n` yields that character; before
    anything else both characters stay."""
    out = []
    i = 0
    while i < len(text):
        if text[i] == "\\" and i + 1 < len(text) and text[i + 1] in _ESCAPES:
            out.append(_ESCAPES[text[i + 1]])
            i += 2
        else:
            out.append(text[i])
            i += 1
    return "".join(out)


def tokenize(text):
    """Yield (kind, value): 'word', '{', '}', ';', 'exempt'."""
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c == "\n":
            i += 1
            continue
        if c in " \t\r":
            i += 1
            continue
        if c == "#":
            j = text.find("\n", i)
            comment = text[i + 1:(j if j != -1 else n)]
            if re.match(r"\s*real-ip-check:\s*exempt\b", comment):
                yield ("exempt", comment.strip())
            i = j if j != -1 else n
            continue
        if c in "{};":
            yield (c, c)
            i += 1
            continue
        # one word, read the way nginx's `ngx_conf_read_token` does: the
        # FIRST character decides. A word that starts with `"`/`'` ends at
        # the matching quote (a backslash escapes the next char inside it)
        # and loses that pair — the quotes are syntax. A word that starts
        # with anything else runs to the next whitespace, `;` or `{`, and a
        # `"`/`'`/`#`/`}` inside it is an ordinary character; a backslash
        # makes the next character part of the word, separator or not.
        # Backslash escapes (`\"`, `\'`, `\\`, `\t`, `\r`, `\n`) apply in
        # both. `${var}` is kept whole: its braces belong to the word.
        word_start = i
        word = []              # (text, quoted segment)
        if text[i] in "\"'":
            quote = text[i]
            j = i + 1
            while j < n and text[j] != quote:
                j += 2 if text[j] == "\\" else 1
            if j >= n:
                raise ValueError(f"unterminated quote at offset {i}")
            word.append((text[i + 1:j], True))
            i = j + 1
        while i < n:
            c = text[i]
            if c == "\\" and i + 1 < n:
                word.append((text[i:i + 2], False))
                i += 2
                continue
            if c in " \t\r\n{;":
                break
            if c == "$" and i + 1 < n and text[i + 1] == "{":
                j = text.find("}", i)
                if j == -1:
                    raise ValueError(f"unterminated ${{ at offset {i}")
                word.append((text[i:j + 1], False))
                i = j + 1
                continue
            word.append((c, False))
            i += 1
        if not word:
            raise ValueError(f"empty token at offset {i} ({text[i:i+20]!r})")
        if len(word) == 1 and word[0][1]:
            yield ("word", unquote(word[0][0]))
        elif word[0][1]:
            # text glued to a closing quote: nginx refuses to load this
            yield ("word", text[word_start:i])
        else:
            yield ("word", unquote("".join(part for part, _ in word)))


def parse(text, path):
    # A line holding nothing but a render placeholder (`@@NAME@@`) expands to
    # whole directives or blocks (or to nothing) at render time; it is not
    # syntax this checker can look into.
    text = re.sub(r"(?m)^\s*@@[A-Z0-9_]+@@\s*$", "", text)
    root = Block([], None)
    current = root
    pending = []

    for kind, value in tokenize(text):
        if kind == "word":
            pending.append(value)
        elif kind == "exempt":
            current.items.append(value)
        elif kind == ";":
            if pending:
                current.items.append(Directive(pending))
            pending = []  # a stray ';' is legal in nginx
        elif kind == "{":
            if not pending:
                raise ValueError(f"{path}: '{{' without a directive name")
            block = Block(pending, current)
            directive = Directive([block.args[0]])
            directive.block = block
            current.items.append(directive)
            current = block
            pending = []
        elif kind == "}":
            if pending:
                raise ValueError(f"{path}: directive without ';' before '}}'")
            if current is root:
                raise ValueError(f"{path}: unbalanced '}}'")
            current = current.parent
    if current is not root:
        raise ValueError(f"{path}: unclosed block {current.describe()!r}")
    if pending:
        raise ValueError(f"{path}: directive without ';' at end of file")
    return root


def effective_headers(block, inherited):
    """{header name: [values]} in force inside `block`: what the block sets
    itself, else what it inherits — nginx keeps the inherited set only when
    the block sets no `proxy_set_header` of its own."""
    own = {}
    for item in block.items:
        if isinstance(item, Directive) and item.args[0] == "proxy_set_header" and len(item.args) >= 2:
            own.setdefault(item.args[1].lower(), []).append(
                item.args[2] if len(item.args) >= 3 else "")
    return own or inherited


def x_real_ip_problem(headers):
    """None when `headers` sets X-Real-IP to the peer address; else why not."""
    values = headers.get("x-real-ip")
    if not values:
        return "proxies without setting X-Real-IP"
    if len(values) > 1:
        return "sets X-Real-IP more than once"
    value = values[0]  # one syntactic quote pair is already off (tokenize)
    if value not in ("$remote_addr", "${remote_addr}"):
        return f"sets X-Real-IP to {value or 'an empty string'}, not $remote_addr"
    return None


def walk(block, inherited, path, findings):
    headers = effective_headers(block, inherited)
    exempt = any(isinstance(item, str) for item in block.items)
    directives = [d for d in block.items if isinstance(d, Directive)]
    if any(d.args[0] == "include" for d in directives):
        raise ValueError(f"{path}: `include` at {block.describe()} is not followed by this checker")
    if any(d.args[0] == "proxy_pass" for d in directives):
        if exempt:
            findings.append(("exempt", block.describe(), ""))
        else:
            why = x_real_ip_problem(headers)
            findings.append(("FAIL" if why else "ok", block.describe(), why or ""))
    for item in block.items:
        if isinstance(item, Directive) and item.block is not None and item.args[0] not in DATA_BLOCKS:
            walk(item.block, headers, path, findings)


def self_test():
    """The checker is a gate, so pin what it must and must not flag — and
    how many proxying blocks it saw in each sample: passing because a block
    was never parsed is as bad as a missed header."""
    # (name, ok, FAIL, exempt, needle in the FAIL reason or "", sample)
    cases = [
        ("server-level header is inherited", 2, 0, 0, "", """
server {
    proxy_set_header X-Real-IP $remote_addr;
    location /omt/api/ { proxy_pass http://omts/api/; }
    location /omt/ws/ { proxy_pass http://omts/ws/; }
}
"""),
        ("a block-level header counts", 1, 0, 0, "", """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP $remote_addr; }
}
"""),
        ("one other header in the block shadows the server level", 0, 1, 0, "without setting", """
server {
    proxy_set_header X-Real-IP $remote_addr;
    location /omt/api/ { proxy_set_header Host $host; proxy_pass http://omts/api/; }
}
"""),
        ("no header at all", 0, 1, 0, "without setting", """
server {
    location = /omt/healthz { proxy_pass http://127.0.0.1:6444/healthz; }
}
"""),
        ("a nested if inherits from its location", 2, 0, 0, "", """
server {
    location /omt/api/ {
        proxy_set_header X-Real-IP $remote_addr;
        if ($request_method = OPTIONS) { proxy_pass http://omts/api/; }
        proxy_pass http://omts/api/;
    }
}
"""),
        ("a shadowed location shadows its if too", 0, 2, 0, "", """
server {
    proxy_set_header X-Real-IP $remote_addr;
    location /omt/api/ {
        proxy_set_header Host $host;
        if ($request_method = OPTIONS) { proxy_pass http://omts/api/; }
        proxy_pass http://omts/api/;
    }
}
"""),
        ("a quoted regex with braces is one argument", 1, 0, 0, "", """
server {
    proxy_set_header X-Real-IP $remote_addr;
    location ~ "^/omt/(a|b){1,2}/x$" { proxy_pass http://omts; }
}
"""),
        ("a quoted directive name is a directive name", 2, 0, 0, "", """
server {
    "proxy_set_header" X-Real-IP $remote_addr;
    location /omt/api/ { "proxy_pass" http://omts/api/; add_header X-A "a \\"q\\" b"; }
    location /omt/ws/ { proxy_pass http://omts/ws/; }
}
"""),
        ("quotes and braces around the variable are the same to nginx", 3, 0, 0, "", """
server {
    proxy_set_header "X-Real-IP" "$remote_addr";
    location /a/ { proxy_pass http://omts/a/; }
    location /b/ { proxy_pass http://omts/b/; proxy_set_header X-Real-IP '${remote_addr}'; }
    location /c/ { proxy_pass http://omts/c/; proxy_set_header X-Real-IP ${remote_addr}; }
}
"""),
        ("a quote inside the value is part of the value", 0, 2, 0, "\"$remote_addr\", not", """
server {
    proxy_set_header X-Real-IP "'$remote_addr'";
    location /a/ { proxy_pass http://omts/a/; }
    location /b/ { proxy_pass http://omts/b/; proxy_set_header X-Real-IP '"$remote_addr"'; }
}
"""),
        ("an escaped quote inside a value is just a character", 0, 1, 0, '"$remote_addr", not', """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP "\\"$remote_addr\\""; }
}
"""),
        ("a quote inside a plain word is a character", 0, 2, 0, 'ab"cd"ef, not', """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP ab"cd"ef; }
    location /omt/ws/ { proxy_pass http://omts/ws/; proxy_set_header X-"Real"-IP $remote_addr; }
}
"""),
        ("an escaped separator is part of the value", 0, 1, 0, '$remote_addr\\;, not', """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP $remote_addr\\; ; }
}
"""),
        ("a closing brace inside a plain word is a character", 0, 1, 0, '$remote_addr}, not', """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP $remote_addr}; }
}
"""),
        ("text glued to a closing quote is not the bare value", 0, 2, 0, '"$remote_addr"x, not', '''
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP "$remote_addr"x; }
    location /omt/ws/ { proxy_pass http://omts/ws/; proxy_set_header X-Real-IP "$remote_addr"""; }
}
'''),
        ("an escaped quote in a plain word is a character", 0, 1, 0, 'a"b, not', """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP a\\"b; }
}
"""),
        ("text glued to the variable is part of the value", 0, 1, 0, '$remote_addr#frag, not', """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP $remote_addr#frag; }
}
"""),
        ("the client's own header is not the client address", 0, 1, 0, "$http_x_real_ip, not", """
server {
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP $http_x_real_ip; }
}
"""),
        ("an empty value is not an address", 0, 1, 0, "an empty string", """
server {
    proxy_set_header X-Real-IP $remote_addr;
    location /omt/api/ { proxy_pass http://omts/api/; proxy_set_header X-Real-IP ""; }
}
"""),
        ("two definitions in one block conflict", 0, 1, 0, "more than once", """
server {
    location /omt/api/ {
        proxy_pass http://omts/api/;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Real-IP $http_x_real_ip;
    }
}
"""),
        ("a bad value nested deeper wins over the good one", 1, 1, 0, "$http_x_real_ip, not", """
server {
    location /omt/api/ {
        proxy_set_header X-Real-IP $remote_addr;
        if ($arg_x) { proxy_set_header X-Real-IP $http_x_real_ip; proxy_pass http://omts/api/; }
        proxy_pass http://omts/api/;
    }
}
"""),
        ("a data block's key is not a directive", 0, 0, 0, "", """
http {
    map $http_upgrade $omt_connection {
        proxy_pass upgrade;
        default      close;
    }
    server { return 404; }
}
"""),
        ("exempt marker inside the block is honoured", 0, 0, 1, "", """
server {
    location /omt/agent-mock/ {
        # real-ip-check: exempt — a test double, not omts
        proxy_pass http://127.0.0.1:8787/;
    }
}
"""),
        ("exempt marker outside the block exempts nothing", 0, 1, 0, "", """
server {
    # real-ip-check: exempt — too far up to count
    location /omt/agent-mock/ { proxy_pass http://127.0.0.1:8787/; }
}
"""),
        ("a whole-line render placeholder is skipped", 1, 0, 0, "", """
server {
    proxy_set_header X-Real-IP $remote_addr;
    location /omt/api/ { proxy_pass http://omts/api/; }
}
@@MIRROR_HTTP_REDIRECT@@
"""),
        ("an empty file", 0, 0, 0, "", "# nothing to proxy\n"),
    ]
    status = 0
    for name, want_ok, want_fail, want_exempt, needle, text in cases:
        findings = []
        walk(parse(text, "<self-test>"), {}, "<self-test>", findings)
        got = [sum(1 for f in findings if f[0] == kind) for kind in ("ok", "FAIL", "exempt")]
        reasons = " | ".join(f[2] for f in findings if f[0] == "FAIL")
        if got != [want_ok, want_fail, want_exempt] or (needle and needle not in reasons):
            status = 1
            print(f"FAIL self-test '{name}': expected ok/fail/exempt {want_ok}/{want_fail}/{want_exempt}"
                  f"{f' with {needle!r}' if needle else ''}, got {'/'.join(map(str, got))} {reasons}")
        else:
            print(f"PASS self-test '{name}'")
    for name, text, needle in (
        ("include is refused", "http { include /etc/nginx/mime.types; }\n", "`include`"),
        ("unbalanced brace", "server {\n", "unclosed block"),
        ("stray directive", "server { proxy_pass http://x; }\nfoo\n", "without ';'"),
        ("an unterminated quote", 'server { add_header X "oops; }\n', "unterminated quote"),
    ):
        try:
            walk(parse(text, "<self-test>"), {}, "<self-test>", [])
        except ValueError as exc:
            if needle in str(exc):
                print(f"PASS self-test '{name}'")
            else:
                status = 1
                print(f"FAIL self-test '{name}': wrong error {exc!r}")
        else:
            status = 1
            print(f"FAIL self-test '{name}': no error")
    return status


def main(argv):
    if argv[1:] == ["--self-test"]:
        return self_test()
    if len(argv) < 2:
        print(__doc__.strip().split("\n\n")[-1], file=sys.stderr)
        return 2
    status = 0
    for path in argv[1:]:
        findings = []
        try:
            with open(path, encoding="utf-8") as fh:
                root = parse(fh.read(), path)
            walk(root, {}, path, findings)
        except (ValueError, OSError) as exc:
            print(f"FAIL {path}: {exc}")
            status = 1
            continue
        proxied = [f for f in findings if f[0] != "ok"]
        print(f"{'FAIL' if any(f[0] == 'FAIL' for f in proxied) else 'PASS'} {path}: "
              f"{len([f for f in findings if f[0] == 'ok'])} proxying blocks set X-Real-IP"
              + (f", {len(proxied)} do not" if any(f[0] == 'FAIL' for f in proxied) else "")
              + (f", {len([f for f in proxied if f[0] == 'exempt'])} exempt" if any(f[0] == 'exempt' for f in proxied) else ""))
        for kind, where, why in proxied:
            print(f"  {kind}: {where}" + (f" — {why}" if why else ""))
            if kind == "FAIL":
                status = 1
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv))
