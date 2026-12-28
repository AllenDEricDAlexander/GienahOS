// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "GienahBalance",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "GienahBalance", targets: ["Balance"])],
    targets: [
        .executableTarget(name: "Balance"),
        .testTarget(name: "BalanceTests", dependencies: ["Balance"])
    ],
    swiftLanguageVersions: [.v5]
)
