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

// ── Release-подпись APK (Фаза 0, 24.12.2026) ──
// Единый приватный release keystore для King Orch Android и ProxyHydra Android
// лежит ВНЕ git. Креды берутся из env (приоритет) или из signing.properties,
// путь к которому передаёт scripts/android-build.cjs (HYDRA_SIGNING_PROPERTIES);
// локальный gen/android/signing.properties тоже подхватывается (он gitignored).
// Release-сборка без креды падает fail-closed: неподписанный/дебажный APK не
// должен уехать в релиз (rule: signature-AIDL требует один release-ключ).
val signingPropsFile: File? = sequenceOf(
    System.getenv("HYDRA_SIGNING_PROPERTIES")?.takeIf { it.isNotBlank() }?.let { file(it) },
    file("signing.properties"),
).filterNotNull().firstOrNull { it.isFile }
val signingProps = Properties().apply {
    signingPropsFile?.inputStream()?.use { load(it) }
}
val releaseKeyStoreFile: File? = (
    System.getenv("HYDRA_KEYSTORE")?.takeIf { it.isNotBlank() }
        ?: signingProps.getProperty("keystore")?.takeIf { it.isNotBlank() }
    )?.let { raw ->
    val f = File(raw)
    if (f.isAbsolute) f else File(signingPropsFile?.parentFile ?: projectDir, raw)
}
val releaseStorePassword = System.getenv("HYDRA_KEYSTORE_PASSWORD")?.takeIf { it.isNotBlank() }
    ?: signingProps.getProperty("storepass")?.takeIf { it.isNotBlank() }
val releaseKeyAlias = System.getenv("HYDRA_KEY_ALIAS")?.takeIf { it.isNotBlank() }
    ?: signingProps.getProperty("alias")?.takeIf { it.isNotBlank() }
val releaseKeyPassword = System.getenv("HYDRA_KEY_PASSWORD")?.takeIf { it.isNotBlank() }
    ?: signingProps.getProperty("keypass")?.takeIf { it.isNotBlank() }
val releaseSigningReady = releaseKeyStoreFile?.isFile == true &&
    releaseStorePassword != null && releaseKeyAlias != null && releaseKeyPassword != null
val releaseTaskRequested = gradle.startParameter.taskNames.any {
    it.contains("release", ignoreCase = true) || it == "build" || it.endsWith(":build")
}
if (releaseTaskRequested && !releaseSigningReady) {
    throw GradleException(
        "Release-подпись APK не настроена: задайте HYDRA_SIGNING_PROPERTIES " +
            "(signing.properties с keystore/storepass/alias/keypass) либо env " +
            "HYDRA_KEYSTORE/HYDRA_KEYSTORE_PASSWORD/HYDRA_KEY_ALIAS/HYDRA_KEY_PASSWORD. " +
            "Неподписанный release APK не собирается."
    )
}

android {
    compileSdk = 36
    namespace = "com.kingorch.app"
    defaultConfig {
        // Живой автоскан QR (11.12.2026): getUserMedia требует CAMERA в
        // манифесте. Манифест лежит в gitignored gen/** и на чистом клоне
        // теряется — поэтому разрешение приходит через manifestPlaceholders
        // из ЭТОГО отслеживаемого файла (механизм уже работает для
        // usesCleartextTraffic ниже), а не правкой манифеста вручную.
        manifestPlaceholders["cameraPermission"] = "true"
        // Встроенный gateway слушает только 127.0.0.1 по HTTP: WebView грузит
        // дашборд с этого адреса, а android:usesCleartextTraffic=false блокирует
        // его net::ERR_CLEARTEXT_NOT_PERMITTED (доказано на Android 15).
        manifestPlaceholders["usesCleartextTraffic"] = "true"
        applicationId = "com.kingorch.app"
        // minSdk 29 (Android 10+): обязателен для ConnectivityManager.getConnectionOwnerUid()
        // (защита от SO_BINDTODEVICE-слива IP) и Android-сборок Aether v2.4+.
        minSdk = 29
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    signingConfigs {
        if (releaseSigningReady) {
            create("release") {
                storeFile = releaseKeyStoreFile
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }
    buildTypes {
        getByName("debug") {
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
            if (releaseSigningReady) {
                signingConfig = signingConfigs.getByName("release")
            }
            isMinifyEnabled = true
            proguardFiles(
                *fileTree(".") { include("**/*.pro") }
                    .plus(getDefaultProguardFile("proguard-android-optimize.txt"))
                    .toList().toTypedArray()
            )
            // Размер APK (05.12.2026): AGP по умолчанию кладёт .so БЕЗ сжатия
            // (Stored), т.к. extractNativeLibs=false и загрузчик маппит их прямо
            // из APK. Для нашего .so это 78.9 МБ из 100 МБ APK; gzip-9 даёт 35.0 МБ
            // (измерено). useLegacyPackaging=true включает сжатие .so в APK —
            // цена: +35 МБ распакованных .so на диске телефона (не в RAM),
            // выигрыш: APK ~55 МБ, что и нужно для раздачи людям.
            packaging {
                jniLibs.useLegacyPackaging = true
            }
        }
    }
    kotlinOptions {
        jvmTarget = "1.8"
    }
    buildFeatures {
        buildConfig = true
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = "tauri.build.gradle.kts")