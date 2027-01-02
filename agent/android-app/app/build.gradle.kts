plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val releaseKeyStore = providers.environmentVariable("GH_ANDROID_KEYSTORE")
val releaseStorePassword = providers.environmentVariable("GH_ANDROID_STORE_PASSWORD")
val releaseKeyAlias = providers.environmentVariable("GH_ANDROID_KEY_ALIAS")
val releaseKeyPassword = providers.environmentVariable("GH_ANDROID_KEY_PASSWORD")
val moduleAssetDir = providers.gradleProperty("ghosthandModuleAssets")

android {
    namespace = "com.ghosthand.agent"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.ghosthand.agent"
        minSdk = 28
        targetSdk = 35
        versionCode = providers.gradleProperty("ghosthandVersionCode").orNull?.toInt() ?: 21000
        versionName = providers.gradleProperty("ghosthandVersion").orNull ?: "2.10.0"
    }
    signingConfigs {
        if (releaseKeyStore.isPresent) {
            create("ghosthandRelease") {
                storeFile = file(releaseKeyStore.get())
                storePassword = releaseStorePassword.get()
                keyAlias = releaseKeyAlias.get()
                keyPassword = releaseKeyPassword.get()
            }
        }
    }
    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("ghosthandRelease")
        }
    }
    sourceSets.getByName("main") {
        moduleAssetDir.orNull?.let { assets.srcDir(it) }
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.activity:activity-compose:1.10.0")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.media3:media3-exoplayer:1.6.1")
    implementation("androidx.media3:media3-session:1.6.1")
    implementation("androidx.camera:camera-camera2:1.4.1")
    implementation("androidx.camera:camera-lifecycle:1.4.1")
    implementation("androidx.camera:camera-view:1.4.1")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")
    implementation("com.github.topjohnwu.libsu:core:6.0.0")
    implementation("com.google.zxing:core:3.5.3")
}
