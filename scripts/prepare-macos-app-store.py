#!/usr/bin/env python3
"""Prepare Mac App Store signing inputs or verify the signed macOS app."""

import argparse
from datetime import datetime, timezone
from hashlib import sha1
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
from tempfile import TemporaryDirectory
from xml.etree import ElementTree

DESKTOP = Path(__file__).resolve().parents[1] / "crates" / "omtn-desktop"
PRIVACY_MANIFEST = DESKTOP / "PrivacyInfo.xcprivacy"
PRIVACY_RESOURCE = Path("Resources") / PRIVACY_MANIFEST.name
DESKTOP_INFO = DESKTOP / "Info.plist"
ENCRYPTION_DECLARATION_KEY = "ITSAppUsesNonExemptEncryption"
ENCRYPTION_CODE_KEY = "ITSEncryptionExportComplianceCode"


def profile_identity(profile, bundle_id):
    entitlements = profile.get("Entitlements", {})
    teams = profile.get("TeamIdentifier", [])
    prefixes = profile.get("ApplicationIdentifierPrefix", [])
    if (
        "OSX" not in profile.get("Platform", [])
        or profile.get("ProvisionsAllDevices")
        or profile.get("ProvisionedDevices")
        or entitlements.get("get-task-allow")
        or entitlements.get("com.apple.security.get-task-allow")
        or not profile.get("DeveloperCertificates")
        or len(teams) != 1
    ):
        raise ValueError("Expected a Mac App Store Connect distribution profile")
    expiry = profile.get("ExpirationDate")
    if not isinstance(expiry, datetime):
        raise ValueError("The provisioning profile has no expiration date")
    if expiry.tzinfo is None:
        expiry = expiry.replace(tzinfo=timezone.utc)
    if expiry <= datetime.now(timezone.utc):
        raise ValueError("The provisioning profile expired")

    app_id = entitlements.get("com.apple.application-identifier")
    team = teams[0]
    if (
        not app_id
        or app_id not in {f"{prefix}.{bundle_id}" for prefix in prefixes}
        or entitlements.get("com.apple.developer.team-identifier") != team
    ):
        raise ValueError(f"The provisioning profile is not for {bundle_id} on this team")
    return app_id, team


def read_profile(path):
    payload = subprocess.check_output(["/usr/bin/security", "cms", "-D", "-i", str(path)])
    return plistlib.loads(payload)


def verify_signing_identity(profile, identity):
    listing = subprocess.check_output(
        ["/usr/bin/security", "find-identity", "-v", "-p", "codesigning"], text=True
    )
    matches = {
        fingerprint.upper()
        for fingerprint, name in re.findall(r'^\s*\d+\)\s+([\da-fA-F]{40})[ \t]+"([^"\n]+)"[ \t]*$', listing, re.M)
        if name == identity
    }
    if not matches:
        raise ValueError("No valid application signing identity with that name on this Mac")
    if len(matches) != 1:
        raise ValueError("Application signing identity name is ambiguous on this Mac")
    # security lists SHA-1 identifiers, even for certificates signed with SHA-256.
    profile_certificates = {
        sha1(certificate, usedforsecurity=False).hexdigest().upper()
        for certificate in profile["DeveloperCertificates"]
    }
    if matches.isdisjoint(profile_certificates):
        raise ValueError("Application signing identity does not belong to the provisioning profile")


def encryption_info(approved_code):
    # App Store Connect presents the export questionnaire when both keys are
    # absent. Declaring non-exempt encryption with an empty code fails upload.
    return {ENCRYPTION_DECLARATION_KEY: True, ENCRYPTION_CODE_KEY: approved_code} if approved_code else {}


def verify_app(app, config, store_version, build_number, sandbox, approved_code):
    bundle_id = config["identifier"]
    bundle = config["bundle"]
    icon = DESKTOP / "icons" / "icon.icns"
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    actual_encryption = {key: info[key] for key in (ENCRYPTION_DECLARATION_KEY, ENCRYPTION_CODE_KEY) if key in info}
    if actual_encryption != encryption_info(approved_code) or (
        ENCRYPTION_DECLARATION_KEY in info and info[ENCRYPTION_DECLARATION_KEY] is not True
    ):
        raise ValueError("The app's encryption metadata does not match the selected App Store compliance workflow")
    desktop_info = plistlib.loads(DESKTOP_INFO.read_bytes())
    for key, expected in {
        "NSLocalNetworkUsageDescription": desktop_info["NSLocalNetworkUsageDescription"],
        "NSBonjourServices": desktop_info["NSBonjourServices"],
        "CFBundleIdentifier": bundle_id,
        "CFBundleShortVersionString": store_version,
        "CFBundleVersion": build_number,
        "NSHumanReadableCopyright": bundle["copyright"],
        "LSMinimumSystemVersion": bundle["macOS"]["minimumSystemVersion"],
        "CFBundleIconFile": icon.name,
    }.items():
        actual = info.get(key)
        if actual != expected:
            raise ValueError(f"{key} is {actual!r}; expected {expected!r}")

    packaged_icon = contents / "Resources" / icon.name
    if packaged_icon.read_bytes() != icon.read_bytes():
        raise ValueError("The bundled Mac app icon differs from the source icon")

    packaged_privacy = contents / PRIVACY_RESOURCE
    if plistlib.loads(packaged_privacy.read_bytes()) != plistlib.loads(PRIVACY_MANIFEST.read_bytes()):
        raise ValueError("The bundled privacy manifest differs from the Mac App Store declaration")

    executable = info.get("CFBundleExecutable", "")
    if not executable or executable in (".", "..") or Path(executable).name != executable:
        raise ValueError("CFBundleExecutable must name a file inside Contents/MacOS")
    executable_path = contents / "MacOS" / executable
    architectures = subprocess.check_output(
        ["/usr/bin/xcrun", "lipo", "-archs", str(executable_path)], text=True
    ).split()
    if "arm64" not in architectures:
        raise ValueError("The Mac App Store app must include Apple Silicon code")

    profile = read_profile(contents / "embedded.provisionprofile")
    app_id, team = profile_identity(profile, bundle_id)
    required = {
        **sandbox,
        "com.apple.application-identifier": app_id,
        "com.apple.developer.team-identifier": team,
    }
    subprocess.run(
        [
            "/usr/bin/codesign", "--verify", "--strict", "--deep", "--all-architectures",
            "-R=anchor apple generic", str(app),
        ],
        check=True,
    )

    with TemporaryDirectory(prefix="omt-mac-signature-") as directory:
        for architecture in architectures:
            display = ["/usr/bin/codesign", "--display", "--architecture", architecture]
            entitlement_bytes = subprocess.check_output(
                [*display, "--entitlements", "-", "--xml", str(app)], stderr=subprocess.DEVNULL
            )
            signed = plistlib.loads(entitlement_bytes)
            for entitlement, value in required.items():
                if signed.get(entitlement) != value:
                    raise ValueError(f"{architecture} has unexpected or missing {entitlement}")
            for entitlement in signed:
                if (
                    entitlement.startswith("com.apple.security.temporary-exception.")
                    or (
                        entitlement in ("get-task-allow", "com.apple.security.get-task-allow")
                        and signed[entitlement] is True
                    )
                ):
                    raise ValueError(f"{architecture} unexpectedly enables {entitlement}")

            prefix = Path(directory) / f"{architecture}-cert-"
            subprocess.run(
                [*display, f"--extract-certificates={prefix}", str(app)],
                check=True,
                stderr=subprocess.DEVNULL,
            )
            leaf = Path(f"{prefix}0").read_bytes()
            if leaf not in profile["DeveloperCertificates"]:
                raise ValueError(f"{architecture} was signed by a certificate outside the embedded profile")
    print(f"Verified {bundle_id} {store_version} ({build_number}), {', '.join(architectures)}")


def packaged_application(expanded, bundle_id):
    # productbuild --component emits one package and a Distribution that
    # chooses its install location. Check both before inspecting the app.
    packages = list(expanded.glob("*/PackageInfo"))
    if len(packages) != 1:
        raise ValueError("Expected exactly one component in the Mac App Store package")
    package = packages[0].parent
    info = ElementTree.parse(packages[0]).getroot()
    distribution = ElementTree.parse(expanded / "Distribution").getroot()
    choices = distribution.findall(f"./choice[@id='{bundle_id}']")
    references = [p for p in distribution.findall("./pkg-ref") if (p.text or "").strip()]
    if (
        info.tag != "pkg-info"
        or info.get("identifier") != bundle_id
        or info.get("install-location") != "/Applications"
        or info.get("relocatable") != "false"
        or len(choices) != 1
        or choices[0].get("customLocation") != "/Applications"
        or len(references) != 1
        or references[0].get("id") != bundle_id
        or references[0].text.strip() != f"#{package.name}"
    ):
        raise ValueError("The package must install its single app component in /Applications")

    source = json.loads((DESKTOP / "tauri.conf.json").read_text())
    app_name = source["productName"] + ".app"
    contents = list((package / "Payload").iterdir())
    if len(contents) != 1 or contents[0].name != app_name or not contents[0].is_dir() or contents[0].is_symlink():
        raise ValueError(f"Expected only {app_name} at the root of the package payload")
    return contents[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", type=Path, nargs="?", help="Mac App Store Connect .provisionprofile")
    parser.add_argument("output_dir", type=Path, nargs="?", help="New private directory for generated signing inputs")
    verify = parser.add_mutually_exclusive_group()
    verify.add_argument("--verify-app", type=Path, metavar="APP", help="Verify an existing signed .app without changing it")
    verify.add_argument("--verify-expanded-pkg", type=Path, metavar="DIR",
                        help="Verify the layout and signed app of a PKG already checked by pkgutil and expanded")
    parser.add_argument("--signing-identity", help="Verify the exact application signing identity name in Keychain")
    parser.add_argument("--store-version", required=True, help="Marketing version on the macOS draft")
    parser.add_argument("--build-number", required=True, help="Apple CFBundleVersion")
    args = parser.parse_args()
    approved_code = os.environ.get("OMT_MAC_STORE_ENCRYPTION_CODE", "").strip()

    if not re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,2}", args.build_number):
        parser.error("--build-number must be a numeric Apple build number")
    version = args.store_version
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*))?", version):
        parser.error("--store-version must be a dotted numeric version")
    # The bundle version field in Tauri requires three semantic-version segments.
    if version.count(".") == 1:
        version += ".0"

    config = json.loads((DESKTOP / "tauri.appstore.conf.json").read_text())
    sandbox = plistlib.loads((DESKTOP / "AppStore.entitlements").read_bytes())
    if args.verify_app is not None or args.verify_expanded_pkg is not None:
        if any(value is not None for value in (args.profile, args.output_dir, args.signing_identity)):
            parser.error("verification does not take profile, output_dir or --signing-identity")
        if args.verify_expanded_pkg is not None:
            app = packaged_application(args.verify_expanded_pkg.resolve(strict=True), config["identifier"])
        else:
            app = args.verify_app.resolve(strict=True)
        verify_app(app, config, version, args.build_number, sandbox, approved_code)
        return
    if args.profile is None or args.output_dir is None:
        parser.error("profile and output_dir are required when preparing signing inputs")
    profile = args.profile.resolve(strict=True)
    output = args.output_dir.resolve()
    provisioning = read_profile(profile)
    app_id, team = profile_identity(provisioning, config["identifier"])
    if args.signing_identity is not None:
        verify_signing_identity(provisioning, args.signing_identity)

    entitlements = {
        **sandbox,
        "com.apple.application-identifier": app_id,
        "com.apple.developer.team-identifier": team,
    }

    output.mkdir(mode=0o700)
    signed_entitlements = output / "AppStore.entitlements"
    signed_entitlements.write_bytes(plistlib.dumps(entitlements))
    info = plistlib.loads(DESKTOP_INFO.read_bytes())
    info.update(encryption_info(approved_code))
    info_path = output / "AppStore.Info.plist"
    info_path.write_bytes(plistlib.dumps(info))
    config["version"] = version
    macos = config["bundle"]["macOS"]
    macos["bundleVersion"] = args.build_number
    macos["entitlements"] = str(signed_entitlements)
    macos["infoPlist"] = str(info_path)
    macos["files"] = {
        "embedded.provisionprofile": str(profile),
        str(PRIVACY_RESOURCE): str(PRIVACY_MANIFEST),
    }
    override = output / "tauri.appstore.conf.json"
    override.write_text(json.dumps(config, indent=2) + "\n")
    print(override)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, ElementTree.ParseError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error))
