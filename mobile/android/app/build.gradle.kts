import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.kotlin.serialization)
}

/** The ABIs the Rust core is built for, and so the only ones the APK carries. */
val coreAbis = listOf("arm64-v8a", "x86_64")

/**
 * Testing only (`-Phal.noTailnetCheck=true`): an emulator has no tailnet
 * address, so a release build can't be tried there with the check on. A
 * release built with it says so in its version name.
 */
val noTailnetCheck = providers.gradleProperty("hal.noTailnetCheck").map { it.toBoolean() }.getOrElse(false)

android {
    namespace = "com.halicarnassus.android"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }
    ndkVersion = "29.0.14206865"

    defaultConfig {
        applicationId = "com.halicarnassus.android"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        // Only what the core is built for: JNA ships more ABIs, and a phone
        // picking one of those would crash at the first call into Rust.
        ndk {
            abiFilters += coreAbis
        }
        buildConfigField("boolean", "TAILNET_CHECK", (!noTailnetCheck).toString())
    }

    buildTypes {
        release {
            // Debug-signed until there's a release key, so it installs for testing.
            signingConfig = signingConfigs.getByName("debug")
            if (noTailnetCheck) versionNameSuffix = "-no-tailnet-check"
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }
}

composeCompiler {
    // The core's records are immutable (uniffi.toml): let Compose skip on them.
    stabilityConfigurationFiles.add(rootProject.layout.projectDirectory.file("compose-stability.conf"))
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

// ---------------------------------------------------------------------------
// The Rust core (mobile/core): built for the phone ABIs with cargo-ndk, and
// its Kotlin bindings generated from the built library with uniffi-bindgen.

val coreSources = rootProject.layout.projectDirectory.dir("../core")
val protoSources = rootProject.layout.projectDirectory.dir("../../crates/remote-proto")

/** Cargo from rustup, which Gradle's daemon may not have on its PATH. */
fun cargoPath(): String {
    val home = File(System.getProperty("user.home"), ".cargo/bin/cargo")
    return if (home.canExecute()) home.path else "cargo"
}

abstract class CargoNdkTask @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val coreDir: DirectoryProperty

    @get:Input
    abstract val cargo: Property<String>

    @get:Input
    abstract val ndkDir: Property<String>

    @get:Input
    abstract val abis: ListProperty<String>

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun build() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        exec.exec {
            workingDir = coreDir.get().asFile
            environment("ANDROID_NDK_HOME", ndkDir.get())
            val targets = abis.get().flatMap { listOf("-t", it) }
            commandLine(
                listOf(cargo.get(), "ndk") + targets +
                    listOf("-P", "29", "-o", out.path, "build", "--release", "-p", "hal-mobile-core"),
            )
        }
    }
}

abstract class UniffiBindgenTask @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:InputDirectory
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val libraries: DirectoryProperty

    @get:Internal
    abstract val coreDir: DirectoryProperty

    @get:Input
    abstract val cargo: Property<String>

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun generate() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        val library = libraries.get().asFile.resolve("arm64-v8a/libhal_mobile_core.so")
        exec.exec {
            workingDir = coreDir.get().asFile
            commandLine(
                cargo.get(), "run", "-q", "-p", "uniffi-bindgen", "--", "generate",
                "--library", library.path, "--language", "kotlin", "--no-format", "--out-dir", out.path,
            )
        }
    }
}

val cargoNdk = tasks.register<CargoNdkTask>("cargoNdk") {
    sources.from(
        coreSources.file("Cargo.toml"),
        coreSources.file("Cargo.lock"),
        coreSources.file("uniffi.toml"),
        coreSources.dir("src"),
        protoSources.dir("src"),
        protoSources.file("Cargo.toml"),
    )
    coreDir.set(coreSources)
    cargo.set(cargoPath())
    ndkDir.set(androidComponents.sdkComponents.ndkDirectory.map { it.asFile.path })
    abis.set(coreAbis)
    outputDir.set(layout.buildDirectory.dir("rust/jniLibs"))
}

val uniffiBindgen = tasks.register<UniffiBindgenTask>("uniffiBindgen") {
    libraries.set(cargoNdk.flatMap { it.outputDir })
    coreDir.set(coreSources)
    cargo.set(cargoPath())
    outputDir.set(layout.buildDirectory.dir("generated/uniffi/kotlin"))
}

androidComponents {
    onVariants { variant ->
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargoNdk, CargoNdkTask::outputDir)
        variant.sources.kotlin?.addGeneratedSourceDirectory(uniffiBindgen, UniffiBindgenTask::outputDir)
    }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.material3)
    implementation(libs.compose.material.icons.extended)
    implementation(libs.compose.ui.tooling.preview)
    debugImplementation(libs.compose.ui.tooling)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.lifecycle.viewmodel.navigation3)
    implementation(libs.androidx.lifecycle.process)
    implementation(libs.androidx.navigation3.runtime)
    implementation(libs.androidx.navigation3.ui)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.kotlinx.serialization.core)
    implementation(libs.coil.compose)
    implementation(libs.okhttp)
    implementation("${libs.jna.get()}@aar")
    implementation(libs.play.services.code.scanner)
    testImplementation(libs.junit)
}
