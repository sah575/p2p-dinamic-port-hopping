import java.util.Properties

// hop Android uygulaması (Faz 6.2): Kotlin + Jetpack Compose arayüz, çekirdek `hopcore`.
plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
    id("org.jetbrains.kotlin.plugin.serialization")
}

// FCM (Faz 6.6, K25): Firebase projesinin değerleri depoya girmez; `local.properties`'ten
// (hop.fcm.appId, hop.fcm.apiKey, hop.fcm.projectId, hop.fcm.senderId) okunur. Yoksa
// uygulama FCM'siz derlenir (uyandırma kapalı, gerisi aynı).
val localProps = Properties().apply {
    rootProject.file("local.properties").takeIf { it.exists() }?.inputStream()?.use { load(it) }
}
fun fcm(key: String): String =
    (localProps.getProperty("hop.fcm.$key") ?: providers.gradleProperty("hop.fcm.$key").orNull ?: "")
        .replace("\"", "")

// Sürüm imzası (Faz 6.7): anahtar deposu depoda değil (`local.properties`: hop.signing.storeFile),
// parolası macOS Anahtar Zinciri'nde (servis hop-apk-signing). Yoksa sürüm APK'sı imzasız kalır.
val signingStore = localProps.getProperty("hop.signing.storeFile")?.let { file(it) }?.takeIf { it.exists() }
fun keychainPassword(): String? = runCatching {
    val p = ProcessBuilder("security", "find-generic-password", "-s", "hop-apk-signing", "-a", "hop", "-w")
        .redirectErrorStream(false).start()
    p.inputStream.bufferedReader().readText().trim().takeIf { p.waitFor() == 0 && it.isNotEmpty() }
}.getOrNull()

android {
    namespace = "hop.app"
    compileSdk = 37
    defaultConfig {
        applicationId = "hop.p2p"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        buildConfigField("String", "FCM_APP_ID", "\"${fcm("appId")}\"")
        buildConfigField("String", "FCM_API_KEY", "\"${fcm("apiKey")}\"")
        buildConfigField("String", "FCM_PROJECT_ID", "\"${fcm("projectId")}\"")
        buildConfigField("String", "FCM_SENDER_ID", "\"${fcm("senderId")}\"")
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    signingConfigs {
        if (signingStore != null) {
            create("release") {
                val pw = keychainPassword() ?: error("imza parolası Anahtar Zinciri'nde yok (hop-apk-signing)")
                storeFile = signingStore
                storePassword = pw
                keyAlias = "hop"
                keyPassword = pw
                storeType = "PKCS12"
            }
        }
    }
    buildTypes {
        release {
            // JNA + UniFFI yansıma kullanıyor: küçültme kapalı (kural yazılınca açılabilir).
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release")
            // Rust çekirdeği yalnızca arm64 için derlenir; JNA'nın diğer mimarileri pakete girmesin.
            ndk { abiFilters += "arm64-v8a" }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    packaging {
        // Hata ayıklamada .so içindeki sembol bilgileri kalsın (yığın izleri için).
        jniLibs.keepDebugSymbols += "**/libhop_ffi.so"
    }
}

kotlin {
    jvmToolchain(17)
}

dependencies {
    implementation(project(":hopcore"))
    val bom = platform("androidx.compose:compose-bom:2026.09.00")
    implementation(bom)
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    debugImplementation("androidx.compose.ui:ui-tooling")
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.11.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.11.1")
    implementation("androidx.lifecycle:lifecycle-process:2.11.1")
    implementation("androidx.core:core-ktx:1.19.1")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.13.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    implementation(platform("com.google.firebase:firebase-bom:35.1.0"))
    implementation("com.google.firebase:firebase-messaging")
    // Google Play Hizmetleri var mı (FCM kullanılabilir mi) denetimi.
    implementation("com.google.android.gms:play-services-base:18.11.0")
    testImplementation("org.jetbrains.kotlin:kotlin-test-junit:2.4.21")
    androidTestImplementation(bom)
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test:core-ktx:1.7.0")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.7.0")
    androidTestImplementation("androidx.test.uiautomator:uiautomator:2.4.1")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("org.jetbrains.kotlin:kotlin-test-junit:2.4.21")
}
