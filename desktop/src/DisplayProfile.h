// Per-monitor display ICC profile retrieval and live display-change observation.
//
// Colour-managed rendering needs the *actual* ICC profile of the monitor displaying the
// window right now — and must re-read it when the window moves to another monitor or when
// macOS switches the monitor's calibrated ICC profile (spec §5, §8 / backlog P2-6).
//
// All AppKit / CoreGraphics calls stay isolated in DisplayProfile.mm so the rest of the
// shell contains no platform-specific code (spec §3).

#pragma once

#include <QByteArray>
#include <QString>
#include <qwindowdefs.h>

#include <cstdint>
#include <functional>
#include <memory>

namespace latent {

/// Display identity, gamut capability, and ICC profile read from macOS for one screen.
struct DisplayProfileInfo {
    uint32_t displayId = 0;   ///< macOS CGDirectDisplayID for the active screen.
    QString screenName;       ///< Human-readable monitor name (e.g. "Studio Display").
    QString colorSpaceName;   ///< Screen's NSColorSpace localized name.
    QString sourceNote;       ///< Diagnostic provenance string.
    QByteArray iccBytes;      ///< Raw ICC profile bytes, or empty if unavailable.
    bool isWideGamut = false; ///< True when the panel supports Display P3 / wide gamut.
};

/// Read the ICC profile and display metadata for the screen currently hosting `winId`.
///
/// Also synchronises the native NSWindow's colour space to that screen's native
/// NSColorSpace so pixels transformed by Little CMS into the monitor's ICC profile are
/// presented 1:1 without sRGB clamping or double colour conversion.
DisplayProfileInfo macosDisplayProfileForWindow(WId winId);

/// Read the ICC profile and display metadata for macOS's main screen (used at startup
/// before a native window exists).
DisplayProfileInfo macosMainDisplayProfile();

/// RAII observer for macOS per-window display and ICC profile change notifications
/// (`NSWindowDidChangeScreenNotification`, `NSWindowDidChangeScreenProfileNotification`,
/// and `NSApplicationDidChangeScreenParametersNotification`).
class DisplayProfileObserver {
public:
    DisplayProfileObserver();
    DisplayProfileObserver(WId winId, std::function<void()> onChanged);
    ~DisplayProfileObserver();

    DisplayProfileObserver(const DisplayProfileObserver &) = delete;
    DisplayProfileObserver &operator=(const DisplayProfileObserver &) = delete;
    DisplayProfileObserver(DisplayProfileObserver &&) noexcept;
    DisplayProfileObserver &operator=(DisplayProfileObserver &&) noexcept;

    bool isActive() const;

private:
    struct Impl;
    std::unique_ptr<Impl> m_impl;
};

}  // namespace latent
