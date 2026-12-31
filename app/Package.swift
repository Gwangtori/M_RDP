// swift-tools-version:5.9
import Foundation
import PackageDescription

// Rust 서버 코어(정적 라이브러리) 위치: ../core/target/release/libmrdp_core.a
let coreLibDir = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .appendingPathComponent("../core/target/release")
    .standardized.path

let package = Package(
    name: "MRDP",
    platforms: [.macOS(.v14)],
    targets: [
        .target(
            name: "CMRDPCore",
            path: "Sources/CMRDPCore",
            linkerSettings: [
                .unsafeFlags(["-L", coreLibDir]),
                .linkedLibrary("mrdp_core"),
            ]
        ),
        .executableTarget(
            name: "MRDP",
            dependencies: ["CMRDPCore"],
            path: "Sources/MRDP",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("Carbon"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("IOKit"),
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("Security"),
                .linkedFramework("ServiceManagement"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("VideoToolbox"),
                .unsafeFlags(["-Xlinker", "-dead_strip"]),
            ]
        ),
    ]
)
