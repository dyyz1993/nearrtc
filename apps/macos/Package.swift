// swift-tools-version:5.9
// NearRTC desktop vertical slice: a macOS host (screen capture + VideoToolbox
// encode + NearRTC sender) and a macOS viewer (NearRTC receiver + VideoToolbox
// decode + Metal display + keyboard/mouse back to the host). The transport
// itself stays the Python supervisor and the Rust worker under network-lab/video.
import PackageDescription

let package = Package(
    name: "neartc-app",
    platforms: [.macOS(.v13)],
    products: [
        .executable(name: "NearRTCHost", targets: ["NearRTCHost"]),
        .executable(name: "NearRTCViewer", targets: ["NearRTCViewer"]),
    ],
    targets: [
        .target(name: "NearRTCWires"),
        .executableTarget(name: "NearRTCHost", dependencies: ["NearRTCWires"]),
        .executableTarget(name: "NearRTCViewer", dependencies: ["NearRTCWires"]),
    ]
)
