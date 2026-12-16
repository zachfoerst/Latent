# Latent desktop shell (Qt Widgets, macOS).
#
# The imaging core is Rust; this project only builds the Qt front end and links the
# `latent_capi` static library that Cargo produces. See docs/decisions/qt.md for why the
# boundary is a C ABI rather than a Qt/Rust binding, and for the LGPL consequences.
#
# Configure + build:  ./desktop/build.sh      (or the cmake commands printed there)
# Run:                ./desktop/build/Latent.app/Contents/MacOS/Latent

cmake_minimum_required(VERSION 3.21)

project(LatentDesktop LANGUAGES CXX OBJCXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_OBJCXX_STANDARD 17)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)
set(CMAKE_AUTOUIC ON)

get_filename_component(LATENT_REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)

# Homebrew's Qt is not on CMake's default search path.
if(NOT CMAKE_PREFIX_PATH)
    foreach(_qt_prefix /opt/homebrew/opt/qtbase /usr/local/opt/qtbase)
        if(EXISTS "${_qt_prefix}")
            list(APPEND CMAKE_PREFIX_PATH "${_qt_prefix}")
        endif()
    endforeach()
endif()

find_package(Qt6 6.5 REQUIRED COMPONENTS Widgets Concurrent Gui Core)

# Native libraries the Rust staticlib links against. They are located explicitly rather
# than through pkg-config because Homebrew's libraw.pc advertises `-lstdc++`, which does
# not exist on Apple platforms (the C++ runtime is libc++).
find_library(LATENT_LIBRAW NAMES raw PATHS /opt/homebrew/lib /usr/local/lib REQUIRED)
find_library(LATENT_LCMS2 NAMES lcms2 PATHS /opt/homebrew/lib /usr/local/lib REQUIRED)

set(LATENT_RUST_LIB "${LATENT_REPO_ROOT}/target/release/liblatent_capi.a")

# Build the Rust core before linking. Cargo is idempotent, so this is cheap on a rebuild.
add_custom_target(latent_rust_core
    BYPRODUCTS "${LATENT_RUST_LIB}"
    COMMAND cargo build --release -p latent-capi --manifest-path "${LATENT_REPO_ROOT}/Cargo.toml"
    WORKING_DIRECTORY "${LATENT_REPO_ROOT}"
    COMMENT "Building the Latent Rust core (latent-capi staticlib)"
    VERBATIM
)


add_library(latent_shell STATIC
    src/EditPanel.cpp
    src/MetadataPanel.cpp
    src/ImportDialogs.cpp
    src/LatentCore.cpp
    src/MainWindow.cpp
    src/LibraryActions.cpp
    src/PhotoListModel.cpp
    src/PhotoView.cpp
    src/SyncDialog.cpp
    src/DisplayProfile.mm
)

add_dependencies(latent_shell latent_rust_core)

set_source_files_properties(src/DisplayProfile.mm PROPERTIES COMPILE_FLAGS "-fobjc-arc")

target_include_directories(latent_shell PUBLIC
    "${CMAKE_CURRENT_SOURCE_DIR}/include"
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
)

target_link_libraries(latent_shell PUBLIC
    Qt6::Widgets
    Qt6::Concurrent
    Qt6::Gui
    Qt6::Core
    "${LATENT_RUST_LIB}"
    "${LATENT_LIBRAW}"
    "${LATENT_LCMS2}"
    c++
    "-framework AppKit"
    "-framework Cocoa"
    "-framework Foundation"
    "-framework CoreGraphics"
    "-framework Security"
    "-framework SystemConfiguration"
)

# Rust's stdlib needs these on macOS.
target_link_libraries(latent_shell PUBLIC "-liconv" "-lresolv")

add_executable(Latent MACOSX_BUNDLE src/main.cpp)
target_link_libraries(Latent PRIVATE latent_shell)

option(LATENT_DESKTOP_TESTS "Build the offscreen Qt library workflow test" OFF)
if(LATENT_DESKTOP_TESTS)
    enable_testing()
    add_executable(library_workflow tests/LibraryWorkflow.cpp)
    add_custom_target(latent_fixture_cli
        COMMAND cargo build -p latent-cli
        WORKING_DIRECTORY "${LATENT_REPO_ROOT}"
        VERBATIM)
    add_dependencies(library_workflow latent_fixture_cli)
    target_link_libraries(library_workflow PRIVATE latent_shell)
    add_test(NAME library_workflow COMMAND library_workflow "${LATENT_REPO_ROOT}/target/debug/latent")
    set_tests_properties(library_workflow PROPERTIES TIMEOUT 40 ENVIRONMENT "QT_QPA_PLATFORM=offscreen;OMP_NUM_THREADS=2")
endif()

set_target_properties(Latent PROPERTIES
    MACOSX_BUNDLE_BUNDLE_NAME "Latent"
    MACOSX_BUNDLE_GUI_IDENTIFIER "local.latent.desktop"
    MACOSX_BUNDLE_BUNDLE_VERSION "0.1.0"
    MACOSX_BUNDLE_SHORT_VERSION_STRING "0.1.0"
    MACOSX_BUNDLE_INFO_PLIST "${CMAKE_CURRENT_SOURCE_DIR}/Info.plist.in"
)

if(NOT CMAKE_BUILD_TYPE)
    set(CMAKE_BUILD_TYPE Release)
endif()
