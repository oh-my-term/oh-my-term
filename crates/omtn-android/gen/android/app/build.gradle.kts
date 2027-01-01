import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}
val androidSigningKeystorePath = System.getenv("OMT_ANDROID_KEYSTORE_PATH") ?: "missing-android-release-keystore"
val androidSigningKeystorePassword = System.getenv("OMT_ANDROID_KEYSTORE_PASSWORD") ?: ""
val androidSigningKeyAlias = System.getenv("OMT_ANDROID_KEY_ALIAS") ?: ""
val androidSigningKeyPassword = System.getenv("OMT_ANDROID_KEY_PASSWORD") ?: ""
val omtTestSigning = System.getenv("OMT_ALLOW_DEV_RELEASE_KEY") == "1" ||
    System.getenv("OMT_ALLOW_ANDROID_DEBUG_KEY") == "1"
val omtDevSetting = providers.environmentVariable("OMT_ANDROID_DEV").orNull
require(omtDevSetting == null || omtDevSetting in setOf("0", "1")) {
    "OMT_ANDROID_DEV must be 0 or 1"
}
val omtDevBuild = omtDevSetting?.let { it == "1" } ?: omtTestSigning
require(!omtTestSigning || omtDevBuild) {
    "Test signing requires the dev application identity"
}

// Play store variant (issue #229): build.rs writes omt-variant.properties
// (`play=true`) when the cargo `billing` feature is on. gradle cannot see
// cargo features, so the marker switches BOTH the Play Billing dependency
// and the src/play/java sourceset (Billing.kt) — the omtd channel builds
// with neither, keeping the direct-install APK free of billing code.
val omtVariantProps = file("omt-variant.properties")
val omtPlayVariant = omtVariantProps.exists() && omtVariantProps.readText().split('\n').any { it.trim() == "play=true" }

android {
    compileSdk = 36
    namespace = "com.ohmyterm.mobile"
    signingConfigs {
        create("release") {
            storeFile = file(androidSigningKeystorePath)
            storePassword = androidSigningKeystorePassword
            keyAlias = androidSigningKeyAlias
            keyPassword = androidSigningKeyPassword
        }
    }
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        manifestPlaceholders["omtOAuthScheme"] = "omt-oauth"
        manifestPlaceholders["omtAppLabel"] = "@string/app_name"
        manifestPlaceholders["omtActivityLabel"] = "@string/main_activity_title"
        applicationId = "com.ohmyterm.mobile"
        minSdk = 26
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        val resolvedVersionName = providers.environmentVariable("OMT_ANDROID_VERSION_NAME").orNull
            ?.takeIf { it.isNotBlank() }
            ?: tauriProperties.getProperty("tauri.android.versionName", "1.0")
        if (omtDevBuild) {
            val devVersionRe = Regex("""^\d+\.\d+\.\d+-0\.dev\.\d{8}\.g[0-9a-f]{7,}(\.dirty)?$""")
            require(devVersionRe.matches(resolvedVersionName)) {
                "Android dev APK versionName must match X.Y.Z-0.dev.YYYYMMDD.g<sha7>[.dirty] " +
                    "(set OMT_ANDROID_VERSION_NAME), got '$resolvedVersionName'"
            }
        }
        versionName = resolvedVersionName
        // #239 R8: DownloadsSink cleanup verification runs as an instrumented
        // test on a real MediaStore (API 29+ semantics) — see
        // src/androidTest/java/com/ohmyterm/mobile/DownloadsSinkCleanupTest.kt.
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    buildTypes {
        getByName("debug") {
            applicationIdSuffix = ".dev"
            manifestPlaceholders["omtOAuthScheme"] = "omt-oauth-dev"
            manifestPlaceholders["omtAppLabel"] = "Oh My Term dev"
            manifestPlaceholders["omtActivityLabel"] = "Oh My Term dev"
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            if (omtDevBuild) {
                applicationIdSuffix = ".dev"
                manifestPlaceholders["omtOAuthScheme"] = "omt-oauth-dev"
                manifestPlaceholders["omtAppLabel"] = "Oh My Term dev"
                manifestPlaceholders["omtActivityLabel"] = "Oh My Term dev"
            }
            isMinifyEnabled = true
            // Resource shrinking rides on R8 (requires isMinifyEnabled): the
            // res/ tree is small (icons, themes, CrashActivity layout) and has
            // no runtime getIdentifier() lookups, while the omta web-bundle
            // ships under assets/ and is untouched by the shrinker. Enforced
            // indirectly by the AVD release smoke after gradle-level changes.
            isShrinkResources = true
            signingConfig = signingConfigs.getByName("release")
            // 16 KB page-size contract (#226): extractNativeLibs=false keeps
            // .so uncompressed and page-aligned inside the APK (the loader
            // mmaps them in place). AGP defaults this for minSdk >= 23; it is
            // pinned explicitly so an AGP/default drift cannot silently
            // regress the Play 16 KB gate. Enforced on the artifact by
            // scripts/release/verify_android_release_artifact.py.
            packaging {
                jniLibs {
                    useLegacyPackaging = false
                }
            }
            proguardFiles(
                *fileTree(".") { include("**/*.pro") }
                    .plus(getDefaultProguardFile("proguard-android-optimize.txt"))
                    .toList().toTypedArray()
            )
        }
    }
    kotlinOptions {
        jvmTarget = "1.8"
    }
    buildFeatures {
        buildConfig = true
    }
    if (omtPlayVariant) {
        sourceSets["main"].java.srcDirs("src/play/java")
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    // The Tauri scanner defaults to downloading its ML Kit model on first use.
    // Package the model so Peers can scan while offline or without Play Services.
    implementation("com.google.mlkit:barcode-scanning:17.3.0")
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.security:security-crypto:1.1.0-alpha06")
    if (omtPlayVariant) {
        // Google Play Billing (issue #229) — Play store variant only. The
        // callback-style artifact (not -ktx): Billing.kt is written with
        // listeners, so the Kotlin extensions add nothing but surface.
        // 9.x floor is store policy (>= 8 required since Aug 2026).
        implementation("com.android.billingclient:billing:9.1.0")
    }
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = "tauri.build.gradle.kts")
