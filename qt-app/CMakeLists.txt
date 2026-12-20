cmake_minimum_required(VERSION 3.22)

# One version for the whole build (ADR-0147): the Cargo workspace version. The app reads it at
# compile time, the Windows version resource is generated from it, and package.ps1 hands the same
# value to the installer.
file(READ "${CMAKE_CURRENT_SOURCE_DIR}/../Cargo.toml" ANCHOR_CARGO_TOML)
if(NOT ANCHOR_CARGO_TOML MATCHES "\\[workspace\\.package\\][^[]*version = \"([0-9]+\\.[0-9]+\\.[0-9]+)\"")
    message(FATAL_ERROR "Cannot read the [workspace.package] version from Cargo.toml")
endif()
set(ANCHOR_VERSION "${CMAKE_MATCH_1}")

project(anchor-qt VERSION ${ANCHOR_VERSION} LANGUAGES CXX)

if(WIN32)
    # The resource compiler embeds the executable's icon and version info; anchor.rc.in is
    # configured from the version above.
    enable_language(RC)
endif()

if(APPLE)
    # MacAppearance.mm applies the Light/Dark choice to the system appearance, which is the only
    # route that restyles native controls (Theme.cpp).
    enable_language(OBJCXX)
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

# 6.6 is the floor for QPalette::Accent, which the brand override sets (Theme.cpp).
find_package(Qt6 6.6 REQUIRED COMPONENTS Widgets Network Svg)
qt_standard_project_setup()

set(ANCHOR_QT_SOURCES
    src/AboutDialog.cpp
    src/AboutDialog.h
    src/AddDialogFrame.cpp
    src/AddDialogFrame.h
    src/AddFlow.cpp
    src/AddFlow.h
    src/AddTypes.h
    src/AddUrlDialog.cpp
    src/AddUrlDialog.h
    src/DownloadCompleteDialog.cpp
    src/DownloadCompleteDialog.h
    src/DownloadFileInfoDialog.cpp
    src/DownloadFileInfoDialog.h
    src/DownloadFileInfoDialogSubmit.cpp
    src/DownloadWindow.cpp
    src/DownloadWindow.h
    src/DuplicateDialog.cpp
    src/DuplicateDialog.h
    src/FilePropertiesDialog.cpp
    src/FilePropertiesDialog.h
    src/FileTypes.cpp
    src/FileTypes.h
    src/Foreground.cpp
    src/Foreground.h
    src/Format.cpp
    src/Format.h
    src/HostClient.cpp
    src/HostClient.h
    src/HostClientTransport.cpp
    src/HostPaths.cpp
    src/HostPaths.h
    src/Icons.cpp
    src/Icons.h
    src/JobSummary.h
    src/JobTableModel.cpp
    src/JobTableModel.h
    src/JobTableView.cpp
    src/JobTableView.h
    src/Log.cpp
    src/Log.h
    src/LogExport.cpp
    src/LogExport.h
    src/MainWindow.cpp
    src/MainWindow.h
    src/MainWindowActions.cpp
    src/MainWindowDialogs.cpp
    src/MainWindowRefresh.cpp
    src/MainWindowUi.cpp
    src/RateTracker.cpp
    src/RateTracker.h
    src/RefreshWaitDialog.cpp
    src/RefreshWaitDialog.h
    src/UpdateDialog.cpp
    src/UpdateDialog.h
    src/UpdateManifest.cpp
    src/UpdateManifest.h
    src/UpdateSignature.cpp
    src/UpdateSignature.h
    src/Updater.cpp
    src/Updater.h
    src/Reveal.cpp
    src/Reveal.h
    src/SettingsDialog.cpp
    src/SettingsDialog.h
    src/SingleInstance.cpp
    src/SingleInstance.h
    src/SpeedGraphWidget.cpp
    src/SpeedGraphWidget.h
    src/TaskbarProgress.cpp
    src/TaskbarProgress.h
    src/Theme.cpp
    src/Theme.h
    src/UiMetrics.h
)

qt_add_library(anchor_qt_lib STATIC ${ANCHOR_QT_SOURCES})
if(APPLE)
    target_sources(anchor_qt_lib PRIVATE
        "${CMAKE_CURRENT_SOURCE_DIR}/src/MacAppearance.h"
        "${CMAKE_CURRENT_SOURCE_DIR}/src/MacAppearance.mm")
endif()
target_include_directories(anchor_qt_lib PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/src)
target_link_libraries(anchor_qt_lib PUBLIC Qt6::Widgets Qt6::Network Qt6::Svg)
if(WIN32)
    target_link_libraries(anchor_qt_lib PRIVATE user32 shell32 ole32 uuid)
endif()

# The About window shows the same notices and LGPLv3 text the installer ships (ADR-0147).
qt_add_resources(anchor_qt_lib "anchor_legal"
    PREFIX "/legal"
    BASE "${CMAKE_CURRENT_SOURCE_DIR}/../scripts/legal"
    FILES
        "${CMAKE_CURRENT_SOURCE_DIR}/../scripts/legal/THIRD-PARTY-NOTICES.md"
        "${CMAKE_CURRENT_SOURCE_DIR}/../scripts/legal/LGPL-3.0.txt")

# The application's own licence, shown first in the About window (ADR-0148).
qt_add_resources(anchor_qt_lib "anchor_license"
    PREFIX "/legal"
    BASE "${CMAKE_CURRENT_SOURCE_DIR}/.."
    FILES "${CMAKE_CURRENT_SOURCE_DIR}/../LICENSE")

qt_add_executable(anchor src/main.cpp)
set_target_properties(anchor PROPERTIES WIN32_EXECUTABLE TRUE)
target_link_libraries(anchor PRIVATE anchor_qt_lib)
target_compile_definitions(anchor PRIVATE ANCHOR_VERSION="${PROJECT_VERSION}")

if(APPLE)
    # A real .app bundle is what a Mac user installs and what the browser handoff points at, so
    # the native messaging manifest names a durable path. The host goes in Contents/MacOS beside
    # the app executable, which is where the app looks for it (HostPaths.cpp). scripts/package-mac.sh
    # adds the Qt runtime and signs the two executables; CMake builds the bundle itself.
    set_target_properties(anchor PROPERTIES
        MACOSX_BUNDLE TRUE
        MACOSX_BUNDLE_INFO_PLIST "${CMAKE_CURRENT_SOURCE_DIR}/Info.plist.in"
        MACOSX_BUNDLE_BUNDLE_NAME "Anchor"
        MACOSX_BUNDLE_GUI_IDENTIFIER "net.creativegeek.anchor"
        MACOSX_BUNDLE_BUNDLE_VERSION "${PROJECT_VERSION}"
        MACOSX_BUNDLE_SHORT_VERSION_STRING "${PROJECT_VERSION}"
        MACOSX_BUNDLE_ICON_FILE "anchor.icns"
        XCODE_ATTRIBUTE_CODE_SIGN_IDENTITY "-"
    )
    # Ad-hoc signing (identity "-") is free and always available. It does not remove Gatekeeper's
    # first-launch prompt; the owner accepted that (docs/shipping.md decision 3).
    set(ANCHOR_MACOS_ICNS "${CMAKE_CURRENT_SOURCE_DIR}/assets/brand/anchor.icns")
    if(EXISTS "${ANCHOR_MACOS_ICNS}")
        target_sources(anchor PRIVATE "${ANCHOR_MACOS_ICNS}")
        set_source_files_properties("${ANCHOR_MACOS_ICNS}" PROPERTIES
            MACOSX_PACKAGE_LOCATION "Resources")
    endif()
endif()

if(WIN32)
    # The resource compiler embeds the icon and version info. Generated so both come from the one
    # version above instead of a second copy that drifts.
    set(ANCHOR_RC_VERSION
        "${PROJECT_VERSION_MAJOR},${PROJECT_VERSION_MINOR},${PROJECT_VERSION_PATCH},0")
    set(ANCHOR_RC_ICON "${CMAKE_CURRENT_SOURCE_DIR}/assets/brand/anchor.ico")
    configure_file(
        "${CMAKE_CURRENT_SOURCE_DIR}/anchor.rc.in"
        "${CMAKE_CURRENT_BINARY_DIR}/anchor.rc"
        @ONLY)
    target_sources(anchor PRIVATE "${CMAKE_CURRENT_BINARY_DIR}/anchor.rc")
endif()

file(GLOB_RECURSE ANCHOR_ASSET_FILES CONFIGURE_DEPENDS
    "${CMAKE_CURRENT_SOURCE_DIR}/assets/brand/*.svg"
    "${CMAKE_CURRENT_SOURCE_DIR}/assets/icons/phosphor/*.svg")
qt_add_resources(anchor "anchor_assets"
    PREFIX "/"
    BASE "${CMAKE_CURRENT_SOURCE_DIR}/assets"
    FILES ${ANCHOR_ASSET_FILES})

include(CTest)
if(BUILD_TESTING)
    find_package(Qt6 6.6 REQUIRED COMPONENTS Test)
    add_subdirectory(tests)
endif()
