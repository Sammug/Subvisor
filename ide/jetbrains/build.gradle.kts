import org.jetbrains.intellij.platform.gradle.IntelliJPlatformType
import org.jetbrains.intellij.platform.gradle.TestFrameworkType
import org.jetbrains.kotlin.gradle.dsl.JvmDefaultMode
import org.jetbrains.kotlin.gradle.dsl.KotlinVersion

plugins {
    id("java")
    id("org.jetbrains.kotlin.jvm") version "2.2.21"
    id("org.jetbrains.kotlin.plugin.serialization") version "2.2.21"
    // Newest 2.x when this project was created; see gradle.properties for the Gradle version.
    id("org.jetbrains.intellij.platform") version "2.20.1"
}

group = "dev.subvisor"
version = providers.gradleProperty("pluginVersion").get()

val platformVersion = providers.gradleProperty("platformVersion").get()
val androidStudio = file(providers.gradleProperty("androidStudioPath").get())
val androidStudioVersion = providers.gradleProperty("androidStudioVersion").get()
val protocolDir = layout.projectDirectory.dir("../../protocol")

kotlin {
    jvmToolchain(21)
    compilerOptions {
        // 251 bundles the Kotlin 2.1 stdlib, which the plugin uses at runtime.
        apiVersion = KotlinVersion.KOTLIN_2_1
        languageVersion = KotlinVersion.KOTLIN_2_1
        // Platform interfaces (ToolWindowFactory, StatusBarWidget…) have JVM default methods. Without this, every
        // implementing class gets bridges that call them, including @Internal ones (getIcon, getAnchor, manage),
        // which verifyPlugin reports as internal API usage.
        jvmDefault = JvmDefaultMode.NO_COMPATIBILITY
    }
}

sourceSets {
    main {
        // Generated from daemon/crates/subvisor-protocol (protocol/scripts/gen.sh). Never copied or edited here.
        kotlin.srcDir(protocolDir.dir("generated/kotlin"))
    }
}

repositories {
    mavenCentral()
    intellijPlatform {
        defaultRepositories()
    }
}

dependencies {
    intellijPlatform {
        intellijIdeaCommunity(platformVersion)
        bundledPlugin("Git4Idea")
        // Tests only: a language with real error highlighting for the Send to Subvisor diagnostics test.
        testBundledPlugin("com.intellij.java")
        testFramework(TestFrameworkType.Platform)
        pluginVerifier()
    }
    // kotlinx-serialization-json ships with the platform (251: 1.7.3 inside lib/util-8.jar; 253: 1.8.1) and is
    // visible to plugins, so it is not bundled. This compile-only copy of the oldest supported version gives the
    // serialization compiler plugin a versioned jar to check; util-8.jar has no manifest, which fails compilation.
    compileOnly("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3") {
        exclude(group = "org.jetbrains.kotlin")
    }
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.opentest4j:opentest4j:1.3.0")
}

intellijPlatform {
    pluginConfiguration {
        id = "dev.subvisor.jetbrains"
        name = "Subvisor"
        version = project.version.toString()
        ideaVersion {
            sinceBuild = providers.gradleProperty("pluginSinceBuild")
            untilBuild = providers.gradleProperty("pluginUntilBuild")
        }
    }
    pluginVerification {
        ides {
            create(IntelliJPlatformType.IntellijIdeaCommunity, platformVersion)
            if (androidStudio.exists()) {
                local(androidStudio)
            } else {
                create(IntelliJPlatformType.AndroidStudio, androidStudioVersion)
            }
        }
    }
}

// `runIde` starts the local Android Studio (falls back to IntelliJ IDEA Community when it is missing).
if (androidStudio.exists()) {
    val runAndroidStudio by intellijPlatformTesting.runIde.registering {
        localPath = androidStudio
    }
    tasks.runIde {
        dependsOn(runAndroidStudio)
        enabled = false
    }
}

tasks.test {
    systemProperty("subvisor.protocolDir", protocolDir.asFile.absolutePath)
    // Re-run when a golden fixture changes.
    inputs.dir(protocolDir.dir("fixtures")).withPathSensitivity(PathSensitivity.RELATIVE)
}
