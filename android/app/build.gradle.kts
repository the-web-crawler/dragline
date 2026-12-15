import java.time.LocalDateTime
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Release signing is optional: put storeFile/storePassword/keyAlias/keyPassword in
// android/keystore.properties (never committed). Without it, release builds are unsigned.
val keystoreProps = Properties().apply {
    val f = rootProject.file("keystore.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}

android {
    namespace = "com.twc.dragline"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.arachnida_apps.twc.dragline"
        minSdk = 26
        targetSdk = 34
        versionCode = 2
        versionName = "0.2.0"
        // When this APK was built, so the computer can say which build a phone is running.
        // SOURCE_DATE_EPOCH fixes it, so that others can rebuild a release byte for byte.
        val built = System.getenv("SOURCE_DATE_EPOCH")?.let { LocalDateTime.ofEpochSecond(it.toLong(), 0, ZoneOffset.UTC) } ?: LocalDateTime.now()
        buildConfigField("String", "BUILD", "\"${built.format(DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm"))}\"")
    }

    signingConfigs {
        if (keystoreProps.getProperty("storeFile") != null) {
            create("release") {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }

    sourceSets["main"].java.srcDirs("src/main/kotlin")
    sourceSets["test"].java.srcDirs("src/test/kotlin")

    buildFeatures { buildConfig = true }
    packaging { jniLibs { useLegacyPackaging = false } }
    // An encrypted list of dependencies that only Google can read; F-Droid rejects it.
    dependenciesInfo { includeInApk = false; includeInBundle = false }
    lint { abortOnError = false; checkReleaseBuilds = false }
}

dependencies {
    testImplementation("junit:junit:4.13.2")
}
