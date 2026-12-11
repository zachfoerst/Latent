#include "DisplayProfile.h"

#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>

#include <cstring>

namespace latent {

namespace {

/// The colour space macOS reports for the main display.
CGColorSpaceRef copyMainDisplayColorSpace() {
    CGDirectDisplayID display = CGMainDisplayID();
    if (display == kCGNullDirectDisplay) {
        return nullptr;
    }
    // Caller owns the returned reference (Create/Copy rule).
    return CGDisplayCopyColorSpace(display);
}

/// ICC bytes for a CGColorSpace, or nil.
NSData *iccDataFromCGColorSpace(CGColorSpaceRef space) {
    if (space == nullptr) {
        return nil;
    }
    CFDataRef data = CGColorSpaceCopyICCData(space);
    if (data == nullptr) {
        return nil;
    }
    return CFBridgingRelease(data);
}

}  // namespace

QByteArray macosDisplayIcc() {
    @autoreleasepool {
        // First choice: the NSScreen's colour space, which is what AppKit actually uses to
        // draw into this window's context.
        NSScreen *screen = [NSScreen mainScreen];
        if (screen != nil) {
            NSColorSpace *space = [screen colorSpace];
            NSData *data = [space ICCProfileData];
            if (data != nil && [data length] >= 128) {
                return QByteArray(static_cast<const char *>([data bytes]),
                                  static_cast<int>([data length]));
            }
        }

        // Fallback: ask CoreGraphics directly. NSScreen can hand back a named colour space
        // (for example a built-in sRGB) that carries no embedded ICC data, while the
        // display's CGColorSpace usually does.
        CGColorSpaceRef cgSpace = copyMainDisplayColorSpace();
        if (cgSpace != nullptr) {
            NSData *data = iccDataFromCGColorSpace(cgSpace);
            CGColorSpaceRelease(cgSpace);
            if (data != nil && [data length] >= 128) {
                return QByteArray(static_cast<const char *>([data bytes]),
                                  static_cast<int>([data length]));
            }
        }
        return QByteArray();
    }
}

QString macosDisplayIccDescription() {
    @autoreleasepool {
        NSScreen *screen = [NSScreen mainScreen];
        if (screen == nil) {
            return QStringLiteral("no NSScreen available");
        }
        NSColorSpace *space = [screen colorSpace];
        const QString name = [space localizedName] != nil
                                 ? QString::fromNSString([space localizedName])
                                 : QStringLiteral("(unnamed colour space)");
        NSData *nsData = [space ICCProfileData];
        if (nsData != nil && [nsData length] >= 128) {
            return QStringLiteral("NSScreen colour space \"%1\", %2 bytes of ICC data")
                .arg(name)
                .arg(static_cast<qulonglong>([nsData length]));
        }
        CGColorSpaceRef cgSpace = copyMainDisplayColorSpace();
        if (cgSpace != nullptr) {
            NSData *data = iccDataFromCGColorSpace(cgSpace);
            CGColorSpaceRelease(cgSpace);
            if (data != nil) {
                return QStringLiteral(
                           "NSScreen colour space \"%1\" carried no ICC data; used the main "
                           "display's CGColorSpace instead (%2 bytes)")
                    .arg(name)
                    .arg(static_cast<qulonglong>([data length]));
            }
        }
        return QStringLiteral("no ICC profile could be read for the main display");
    }
}

}  // namespace latent
