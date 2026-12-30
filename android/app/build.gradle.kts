import dev.detekt.gradle.extensions.FailOnSeverity
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations
import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import java.io.File
import javax.inject.Inject

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.ktlint)
    alias(libs.plugins.detekt)
}

dependencies {
    testImplementation(libs.junit)
}

abstract class BuildRustAndroidTask : DefaultTask() {
    data class RustAndroidTarget(
        val abi: String,
        val rustTriple: String,
        val clangTriple: String,
        val cargoEnvTriple: String,
        val ccEnvTriple: String,
    )

    companion object {
        val supportedTargets: Map<String, RustAndroidTarget> =
            mapOf(
                "arm64-v8a" to
                    RustAndroidTarget(
                        abi = "arm64-v8a",
                        rustTriple = "aarch64-linux-android",
                        clangTriple = "aarch64-linux-android",
                        cargoEnvTriple = "AARCH64_LINUX_ANDROID",
                        ccEnvTriple = "aarch64_linux_android",
                    ),
                "armeabi-v7a" to
                    RustAndroidTarget(
                        abi = "armeabi-v7a",
                        rustTriple = "armv7-linux-androideabi",
                        clangTriple = "armv7a-linux-androideabi",
                        cargoEnvTriple = "ARMV7_LINUX_ANDROIDEABI",
                        ccEnvTriple = "armv7_linux_androideabi",
                    ),
                "x86_64" to
                    RustAndroidTarget(
                        abi = "x86_64",
                        rustTriple = "x86_64-linux-android",
                        clangTriple = "x86_64-linux-android",
                        cargoEnvTriple = "X86_64_LINUX_ANDROID",
                        ccEnvTriple = "x86_64_linux_android",
                    ),
                "x86" to
                    RustAndroidTarget(
                        abi = "x86",
                        rustTriple = "i686-linux-android",
                        clangTriple = "i686-linux-android",
                        cargoEnvTriple = "I686_LINUX_ANDROID",
                        ccEnvTriple = "i686_linux_android",
                    ),
            )
    }

    @get:Inject
    abstract val execOperations: ExecOperations

    @get:Input
    abstract val abis: ListProperty<String>

    @get:Input
    abstract val apiLevel: Property<Int>

    @get:Input
    abstract val releaseBuild: Property<Boolean>

    @get:Internal
    abstract val workspaceDir: DirectoryProperty

    @get:Internal
    abstract val sdkDir: DirectoryProperty

    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val rustSources: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val outputJniLibsDir: DirectoryProperty

    private fun isWindowsHost(): Boolean = System.getProperty("os.name").lowercase().contains("win")

    private fun resolveCargoExecutable(): String {
        val executableName = if (isWindowsHost()) "cargo.exe" else "cargo"
        val pathEntries =
            (System.getenv("PATH") ?: "")
                .split(File.pathSeparatorChar)
                .filter(String::isNotEmpty)
        for (entry in pathEntries) {
            val candidate = File(entry, executableName)
            if (candidate.isFile) {
                return candidate.absolutePath
            }
        }
        val homeCargo = File(System.getProperty("user.home"), ".cargo/bin/$executableName")
        if (homeCargo.isFile) {
            return homeCargo.absolutePath
        }
        return executableName
    }

    private fun compareVersionSegments(
        left: String,
        right: String,
    ): Int {
        val leftParts = left.split(".").map { it.toIntOrNull() ?: 0 }
        val rightParts = right.split(".").map { it.toIntOrNull() ?: 0 }
        val maxLen = maxOf(leftParts.size, rightParts.size)
        for (index in 0 until maxLen) {
            val leftPart = leftParts.getOrElse(index) { 0 }
            val rightPart = rightParts.getOrElse(index) { 0 }
            if (leftPart != rightPart) {
                return leftPart.compareTo(rightPart)
            }
        }
        return left.compareTo(right)
    }

    private fun resolveNdkDirectory(): File {
        val envCandidates =
            listOfNotNull(
                System.getenv("ANDROID_NDK_HOME"),
                System.getenv("ANDROID_NDK_ROOT"),
            ).filter(String::isNotBlank).map(::File)
        for (candidate in envCandidates) {
            if (candidate.isDirectory) {
                return candidate
            }
        }

        val sdkRoot = sdkDir.get().asFile
        val ndkParent = File(sdkRoot, "ndk")
        val installedNdks =
            ndkParent
                .listFiles()
                ?.filter(File::isDirectory)
                ?.sortedWith { left, right -> compareVersionSegments(left.name, right.name) }
                .orEmpty()
        val latestNdk = installedNdks.lastOrNull()
        if (latestNdk != null) {
            return latestNdk
        }

        val legacyNdk = File(sdkRoot, "ndk-bundle")
        if (legacyNdk.isDirectory) {
            return legacyNdk
        }

        throw GradleException(
            "Android NDK not found. Set ANDROID_NDK_HOME or install an NDK under ${ndkParent.absolutePath}.",
        )
    }

    private fun resolveToolchainBinDir(ndkDir: File): File {
        val prebuiltDir = File(ndkDir, "toolchains/llvm/prebuilt")
        val preferredHosts =
            if (isWindowsHost()) {
                listOf("windows-x86_64", "windows")
            } else if (System.getProperty("os.name").lowercase().contains("mac")) {
                listOf("darwin-arm64", "darwin-x86_64")
            } else {
                listOf("linux-x86_64")
            }

        for (host in preferredHosts) {
            val binDir = File(prebuiltDir, "$host/bin")
            if (binDir.isDirectory) {
                return binDir
            }
        }

        val discovered =
            prebuiltDir
                .listFiles()
                ?.firstOrNull { File(it, "bin").isDirectory }
                ?.let { File(it, "bin") }
        if (discovered != null) {
            return discovered
        }

        throw GradleException(
            "Android NDK LLVM toolchain bin directory not found under ${prebuiltDir.absolutePath}.",
        )
    }

    @TaskAction
    fun buildNativeLibraries() {
        val repoRoot = workspaceDir.get().asFile
        val ndkDir = resolveNdkDirectory()
        val toolchainBin = resolveToolchainBinDir(ndkDir)
        val cargo = resolveCargoExecutable()
        val targetApi = apiLevel.get()
        val isRelease = releaseBuild.get()
        val profileDir = if (isRelease) "release" else "debug"
        val linkerSuffix = if (isWindowsHost()) ".cmd" else ""
        val arName = if (isWindowsHost()) "llvm-ar.exe" else "llvm-ar"
        val arExecutable = File(toolchainBin, arName)
        if (!arExecutable.isFile) {
            throw GradleException("NDK archiver not found at ${arExecutable.absolutePath}.")
        }

        val outputRoot = outputJniLibsDir.get().asFile
        if (outputRoot.exists()) {
            outputRoot.deleteRecursively()
        }
        outputRoot.mkdirs()

        val resolvedTargets =
            abis.get().map { abi ->
                val target =
                    supportedTargets[abi]
                        ?: throw GradleException("Unsupported Android ABI: $abi")
                val linker = File(toolchainBin, "${target.clangTriple}$targetApi-clang$linkerSuffix")
                if (!linker.isFile) {
                    throw GradleException("NDK clang linker not found at ${linker.absolutePath}.")
                }
                target to linker
            }
        if (resolvedTargets.isEmpty()) {
            return
        }

        val cargoArgs =
            mutableListOf(
                "build",
                "--locked",
                "-p",
                "zeex-android",
                "--lib",
            )
        if (isRelease) {
            cargoArgs.add("--release")
        }
        for ((target, _) in resolvedTargets) {
            cargoArgs.add("--target")
            cargoArgs.add(target.rustTriple)
        }

        execOperations.exec {
            workingDir = repoRoot
            executable = cargo
            args = cargoArgs
            for ((target, linker) in resolvedTargets) {
                environment("CARGO_TARGET_${target.cargoEnvTriple}_LINKER", linker.absolutePath)
                environment("CARGO_TARGET_${target.cargoEnvTriple}_AR", arExecutable.absolutePath)
                environment("CC_${target.ccEnvTriple}", linker.absolutePath)
                environment("AR_${target.ccEnvTriple}", arExecutable.absolutePath)
            }
        }

        for ((target, _) in resolvedTargets) {
            val builtLibrary =
                File(repoRoot, "target/${target.rustTriple}/$profileDir/libzeex_android.so")
            if (!builtLibrary.isFile) {
                throw GradleException(
                    "Expected Rust Android library missing at ${builtLibrary.absolutePath}.",
                )
            }

            val abiOutputDir = File(outputRoot, target.abi)
            abiOutputDir.mkdirs()
            builtLibrary.copyTo(File(abiOutputDir, "libzeex_android.so"), overwrite = true)
        }
    }
}

val configuredRustAbis: List<String> =
    (providers.gradleProperty("zeexRustAbis").orNull ?: "arm64-v8a,armeabi-v7a")
        .split(",")
        .map(String::trim)
        .filter(String::isNotEmpty)
        .onEach { abi ->
            if (!BuildRustAndroidTask.supportedTargets.containsKey(abi)) {
                val allowed = BuildRustAndroidTask.supportedTargets.keys.joinToString(", ")
                throw GradleException(
                    "Unsupported ABI '$abi' in zeexRustAbis; supported ABIs: $allowed",
                )
            }
        }

android {
    namespace = "com.zeex.app"
    compileSdk = 37

    buildFeatures {
        buildConfig = true
    }

    defaultConfig {
        applicationId = "com.zeex.app"
        minSdk = 33
        targetSdk = 37
        versionCode = 3
        versionName = "0.2.1"
        ndk {
            abiFilters.addAll(configuredRustAbis)
        }
    }

    val signingFile = providers.environmentVariable("ZEEX_KEYSTORE").orNull?.takeIf(String::isNotBlank)
    if (signingFile != null) {
        signingConfigs.create("distribution") {
            storeFile = file(signingFile)
            storePassword = providers.environmentVariable("ZEEX_STORE_PASSWORD").get()
            keyAlias = providers.environmentVariable("ZEEX_KEY_ALIAS").get()
            keyPassword = providers.environmentVariable("ZEEX_KEY_PASSWORD").get()
        }
    }

    buildTypes {
        debug {
            applicationIdSuffix = ".debug"
        }
        release {
            signingConfig = signingConfigs.findByName("distribution")
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

val rustWorkspaceRoot = rootProject.layout.projectDirectory.dir("..")
val rustNativeInputs =
    files(
        rustWorkspaceRoot.file("Cargo.toml"),
        rustWorkspaceRoot.file("Cargo.lock"),
        fileTree(rustWorkspaceRoot.dir("crates")) {
            for (crate in listOf("zeex-core", "zeex-protocol", "zeex-ui", "zeex-server", "zeex-android")) {
                include("$crate/Cargo.toml", "$crate/src/**")
            }
        },
    )

androidComponents {
    onVariants { variant ->
        val capitalizedVariant =
            variant.name.replaceFirstChar { ch ->
                if (ch.isLowerCase()) ch.titlecase() else ch.toString()
            }
        val buildRustTask =
            tasks.register<BuildRustAndroidTask>("buildRustAndroid$capitalizedVariant") {
                abis.set(configuredRustAbis)
                apiLevel.set(33)
                releaseBuild.set(variant.buildType == "release")
                workspaceDir.set(rustWorkspaceRoot)
                sdkDir.set(sdkComponents.sdkDirectory)
                rustSources.from(rustNativeInputs)
                outputJniLibsDir.set(
                    layout.buildDirectory.dir("generated/rustJniLibs/${variant.name}"),
                )
            }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(
            buildRustTask,
            BuildRustAndroidTask::outputJniLibsDir,
        )
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
        allWarningsAsErrors.set(true)
    }
}

ktlint {
    android.set(true)
}

detekt {
    buildUponDefaultConfig.set(true)
    config.setFrom(rootProject.file("detekt.yml"))
    failOnSeverity.set(FailOnSeverity.Warning)
}
