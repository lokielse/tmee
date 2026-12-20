// swift-tools-version:6.2
import PackageDescription

let package = Package(
    name: "TmeeKit",
    platforms: [.macOS(.v26)],
    products: [
        .library(name: "TmeeKit", type: .static, targets: ["TmeeKit"])
    ],
    targets: [
        .target(
            name: "TmeeKit",
            swiftSettings: [.swiftLanguageMode(.v5)]
        )
    ]
)
