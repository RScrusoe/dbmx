// swift-tools-version: 6.2

import PackageDescription

let package = Package(
    name: "MyDBMS",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .executable(name: "MyDBMS", targets: ["MyDBMSApp"]),
        .library(name: "DBMSDomain", targets: ["DBMSDomain"]),
        .library(name: "DBMSConnectors", targets: ["DBMSConnectors"]),
        .library(name: "DBMSPersistence", targets: ["DBMSPersistence"]),
        .library(name: "DBMSPolicy", targets: ["DBMSPolicy"]),
        .library(name: "DBMSFFI", targets: ["DBMSFFI"]),
        .library(name: "DBMSUI", targets: ["DBMSUI"])
    ],
    targets: [
        .target(name: "DBMSDomain"),
        .target(
            name: "DBMSConnectors",
            dependencies: ["DBMSDomain"]
        ),
        .target(
            name: "DBMSPersistence",
            dependencies: ["DBMSDomain"]
        ),
        .target(
            name: "DBMSPolicy",
            dependencies: ["DBMSDomain"]
        ),
        .target(
            name: "DBMSFFI",
            dependencies: [
                "DBMSDomain",
                "DBMSConnectors",
                "DBMSPersistence",
                "DBMSPolicy",
                "my_dbms_ffi"
            ]
        ),
        .systemLibrary(
            name: "my_dbms_ffiFFI",
            path: "Generated/FFI"
        ),
        .target(
            name: "my_dbms_ffi",
            dependencies: ["my_dbms_ffiFFI"],
            path: "Generated/Swift",
            linkerSettings: [
                .unsafeFlags(["target/aarch64-apple-darwin/release/libmy_dbms_ffi.a"])
            ]
        ),
        .target(
            name: "DBMSUI",
            dependencies: ["DBMSDomain", "DBMSFFI"]
        ),
        .executableTarget(
            name: "MyDBMSApp",
            dependencies: ["DBMSFFI", "DBMSUI"]
        ),
        .testTarget(
            name: "ArchitectureSmokeTests",
            dependencies: [
                "DBMSDomain",
                "DBMSConnectors",
                "DBMSPersistence",
                "DBMSPolicy",
                "DBMSFFI"
            ]
        ),
        .testTarget(name: "DBMSFFITests", dependencies: ["DBMSDomain", "DBMSFFI"]),
        .testTarget(name: "DBMSPersistenceTests", dependencies: ["DBMSPersistence"]),
        .testTarget(name: "DBMSUITests", dependencies: ["DBMSFFI", "DBMSUI"])
    ],
    swiftLanguageModes: [.v6]
)
