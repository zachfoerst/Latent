// Display ICC profile retrieval.
//
// Colour-managed rendering needs the *actual* profile of the panel in use. Qt does not
// expose it, so this is the one place the shell drops into AppKit. It is isolated in its
// own translation unit precisely so that the rest of the shell has no platform-specific
// code in it, which is what spec section 3 asks for ("Keep platform-specific integration
// isolated for future Windows support").
//
// Returns an empty QByteArray when no profile could be obtained. Callers must then let
// the core fall back to sRGB and must show the user that it did.

#pragma once

#include <QByteArray>
#include <QString>

namespace latent {

/// ICC profile bytes for the main display, or empty if unavailable.
QByteArray macosDisplayIcc();

/// Human-readable note about where the profile came from, for diagnostics.
QString macosDisplayIccDescription();

}  // namespace latent
