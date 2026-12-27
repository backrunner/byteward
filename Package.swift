// swift-tools-version: 5.10
import PackageDescription

let package = Package(
    name: "ByteWard",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "ByteWard", targets: ["ByteWard"])
    ],
    targets: [
        .systemLibrary(
            name: "CByteWardCore",
            path: "crates/byteward-core/include"
        ),
        .executableTarget(
            name: "ByteWard",
            dependencies: ["CByteWardCore"],
            path: "macos/ByteWardApp",
            exclude: ["Info.plist"],
            linkerSettings: [
                .unsafeFlags(["-L", "target/release", "-lbyteward_core"]),
                .linkedFramework("AppKit"),
                .linkedFramework("SwiftUI"),
                .linkedFramework("IOKit"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("CoreServices"),
                .linkedFramework("Accelerate")
            ]
        ),
        .testTarget(
            name: "ByteWardTests",
            dependencies: ["ByteWard", "CByteWardCore"],
            path: "macos/ByteWardTests",
            linkerSettings: [
                .unsafeFlags(["-L", "target/release", "-lbyteward_core"]),
                .linkedFramework("IOKit"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("CoreServices"),
                .linkedFramework("Accelerate")
            ]
        )
    ]
)
