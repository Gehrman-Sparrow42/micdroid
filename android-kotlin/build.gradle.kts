plugins {
    id("com.android.application") version "9.3.1" apply false
    // Not applied anywhere: pins the Kotlin Gradle Plugin version that AGP's
    // built-in Kotlin support and the Compose compiler plugin use.
    id("org.jetbrains.kotlin.android") version "2.4.20" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.4.20" apply false
}
