// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "MeetilyDiarizationSidecar",
    platforms: [.macOS(.v14)],
    dependencies: [
        .package(
            url: "https://github.com/FluidInference/FluidAudio.git",
            exact: "0.18.7"
        )
    ],
    targets: [
        .executableTarget(
            name: "meetily-diarization",
            dependencies: [
                .product(name: "FluidAudio", package: "FluidAudio")
            ]
        )
    ]
)
