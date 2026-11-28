// Rust çekirdeğinin Kotlin bağlamaları (Faz 6.1): UniFFI ile üretilen `uniffi.hop_ffi` paketi
// ve Android için libhop_ffi.so. Üretilen dosyalar depoya girmez; `scripts/build-rust.sh`
// her derlemede yeniden üretir.
plugins {
    id("com.android.library")
}

val repo = rootDir.parentFile
val genDir = layout.buildDirectory.dir("generated/uniffi")
val jniDir = layout.buildDirectory.dir("rustJniLibs")

android {
    namespace = "hop.core"
    compileSdk = 37
    defaultConfig {
        minSdk = 26
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    sourceSets["main"].kotlin.directories.add(genDir.get().asFile.path)
    sourceSets["main"].jniLibs.directories.add(jniDir.get().asFile.path)
    testOptions {
        unitTests.all {
            // JVM testi bilgisayardaki (Mac/Linux) kütüphaneyi yükler.
            it.systemProperty("jna.library.path", File(repo, "target/debug").path)
            it.systemProperty("hop.repo", repo.path)
            it.environment("HOP_CANDIDATES", "127.0.0.1")
            it.testLogging { events("passed", "failed"); showStandardStreams = true }
        }
    }
}

kotlin {
    jvmToolchain(17)
}

// Rust: bilgisayar kütüphanesi + Kotlin bağlamaları (+ istenirse Android .so'ları).
val buildRust by tasks.registering(Exec::class) {
    workingDir = repo
    commandLine("sh", "android/scripts/build-rust.sh", genDir.get().asFile.path, jniDir.get().asFile.path)
    environment("HOP_ANDROID_ABIS", providers.gradleProperty("hop.abis").getOrElse("arm64-v8a"))
}
tasks.named("preBuild") { dependsOn(buildRust) }

// JVM testi gerçek bir yerel sinyal sunucusu açar.
val buildServer by tasks.registering(Exec::class) {
    workingDir = repo
    commandLine("cargo", "build", "-q", "-p", "hop-server")
}
tasks.withType<Test>().configureEach { dependsOn(buildServer) }

dependencies {
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0")
    testImplementation("net.java.dev.jna:jna:5.19.1")
    testImplementation("org.jetbrains.kotlin:kotlin-test-junit:2.4.21")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.11.0")
    testImplementation("org.json:json:20251224")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("org.jetbrains.kotlin:kotlin-test-junit:2.4.21")
}
