#include "DisplayProfile.h"

#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>

#include <atomic>
#include <utility>

namespace latent {

namespace {

/// Extract the CoreGraphics display ID associated with an NSScreen.
CGDirectDisplayID displayIdForScreen(NSScreen *screen) {
    if (screen == nil) {
        return CGMainDisplayID();
    }
    NSNumber *screenNumber = [[screen deviceDescription] objectForKey:@"NSScreenNumber"];
    if (screenNumber == nil) {
        return CGMainDisplayID();
    }
    return static_cast<CGDirectDisplayID>([screenNumber unsignedIntValue]);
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

/// Read full display identity and ICC profile bytes from a specific NSScreen.
DisplayProfileInfo profileInfoFromScreen(NSScreen *screen) {
    DisplayProfileInfo info;
    if (screen == nil) {
        info.sourceNote = QStringLiteral("no NSScreen available; using sRGB fallback");
        return info;
    }

    const CGDirectDisplayID displayId = displayIdForScreen(screen);
    info.displayId = static_cast<uint32_t>(displayId);

    if ([screen respondsToSelector:@selector(localizedName)]) {
        NSString *loc = [screen localizedName];
        if (loc != nil && [loc length] > 0) {
            info.screenName = QString::fromNSString(loc);
        }
    }
    if (info.screenName.isEmpty()) {
        info.screenName = QStringLiteral("Display %1").arg(info.displayId);
    }

    info.isWideGamut = [screen canRepresentDisplayGamut:NSDisplayGamutP3] ? true : false;

    NSColorSpace *space = [screen colorSpace];
    info.colorSpaceName = (space != nil && [space localizedName] != nil)
                              ? QString::fromNSString([space localizedName])
                              : QStringLiteral("(unnamed colour space)");

    // First choice: the screen's NSColorSpace ICC data, which is what AppKit composites
    // against for this specific display.
    NSData *nsData = [space ICCProfileData];
    if (nsData != nil && [nsData length] >= 128) {
        info.iccBytes = QByteArray(static_cast<const char *>([nsData bytes]),
                                   static_cast<int>([nsData length]));
        info.sourceNote = QStringLiteral("display \"%1\" (#%2, %3): NSScreen colour space \"%4\" "
                                         "(%5 bytes ICC)")
                              .arg(info.screenName)
                              .arg(info.displayId)
                              .arg(info.isWideGamut ? QStringLiteral("wide gamut")
                                                    : QStringLiteral("standard gamut"))
                              .arg(info.colorSpaceName)
                              .arg(static_cast<qulonglong>([nsData length]));
        return info;
    }

    // Fallback: ask CoreGraphics for THIS display's CGColorSpace ICC data.
    if (displayId != kCGNullDirectDisplay) {
        CGColorSpaceRef cgSpace = CGDisplayCopyColorSpace(displayId);
        if (cgSpace != nullptr) {
            NSData *cgData = iccDataFromCGColorSpace(cgSpace);
            CGColorSpaceRelease(cgSpace);
            if (cgData != nil && [cgData length] >= 128) {
                info.iccBytes = QByteArray(static_cast<const char *>([cgData bytes]),
                                           static_cast<int>([cgData length]));
                info.sourceNote = QStringLiteral(
                                      "display \"%1\" (#%2, %3): NSScreen \"%4\" carried no ICC "
                                      "data; read CGDisplayCopyColorSpace (%5 bytes ICC)")
                                      .arg(info.screenName)
                                      .arg(info.displayId)
                                      .arg(info.isWideGamut ? QStringLiteral("wide gamut")
                                                            : QStringLiteral("standard gamut"))
                                      .arg(info.colorSpaceName)
                                      .arg(static_cast<qulonglong>([cgData length]));
                return info;
            }
        }
    }

    info.sourceNote = QStringLiteral("display \"%1\" (#%2): no ICC profile available from macOS; "
                                     "rendering against built-in sRGB fallback")
                          .arg(info.screenName)
                          .arg(info.displayId);
    return info;
}

NSWindow *nsWindowForWId(WId winId) {
    if (winId == 0) {
        return nil;
    }
    NSView *view = (__bridge NSView *)reinterpret_cast<void *>(winId);
    return [view window];
}

}  // namespace

DisplayProfileInfo macosMainDisplayProfile() {
    @autoreleasepool {
        NSScreen *screen = [NSScreen mainScreen];
        if (screen == nil) {
            NSArray<NSScreen *> *screens = [NSScreen screens];
            if ([screens count] > 0) {
                screen = [screens objectAtIndex:0];
            }
        }
        return profileInfoFromScreen(screen);
    }
}

DisplayProfileInfo macosDisplayProfileForWindow(WId winId) {
    @autoreleasepool {
        NSWindow *nsWin = nsWindowForWId(winId);
        NSScreen *screen = nsWin != nil ? [nsWin screen] : nil;
        if (screen == nil) {
            screen = [NSScreen mainScreen];
        }
        if (screen == nil) {
            NSArray<NSScreen *> *screens = [NSScreen screens];
            if ([screens count] > 0) {
                screen = [screens objectAtIndex:0];
            }
        }

        // Keep the window's backing store colour space locked to the screen's native
        // colour space so Little CMS's monitor-profiled RGB pixels pass straight to the
        // panel without sRGB clamping or double colour conversion.
        if (nsWin != nil && screen != nil) {
            NSColorSpace *screenSpace = [screen colorSpace];
            if (screenSpace != nil) {
                [nsWin setColorSpace:screenSpace];
            }
        }

        return profileInfoFromScreen(screen);
    }
}

struct DisplayProfileObserver::Impl {
    id screenObserver = nil;
    id profileObserver = nil;
    id paramsObserver = nil;
    std::shared_ptr<std::atomic<bool>> alive = std::make_shared<std::atomic<bool>>(true);

    ~Impl() {
        alive->store(false);
        @autoreleasepool {
            NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
            if (screenObserver != nil) {
                [nc removeObserver:screenObserver];
                screenObserver = nil;
            }
            if (profileObserver != nil) {
                [nc removeObserver:profileObserver];
                profileObserver = nil;
            }
            if (paramsObserver != nil) {
                [nc removeObserver:paramsObserver];
                paramsObserver = nil;
            }
        }
    }
};

DisplayProfileObserver::DisplayProfileObserver() = default;
DisplayProfileObserver::~DisplayProfileObserver() = default;
DisplayProfileObserver::DisplayProfileObserver(DisplayProfileObserver &&) noexcept = default;
DisplayProfileObserver &DisplayProfileObserver::operator=(DisplayProfileObserver &&) noexcept =
    default;

DisplayProfileObserver::DisplayProfileObserver(WId winId, std::function<void()> onChanged) {
    @autoreleasepool {
        NSWindow *nsWin = nsWindowForWId(winId);
        if (nsWin == nil || !onChanged) {
            return;
        }
        auto impl = std::make_unique<Impl>();
        auto alive = impl->alive;
        auto sharedCb = std::make_shared<std::function<void()>>(std::move(onChanged));

        void (^handler)(NSNotification *) = ^(NSNotification *) {
            if (alive->load()) {
                (*sharedCb)();
            }
        };

        NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
        NSOperationQueue *mainQ = [NSOperationQueue mainQueue];
        impl->screenObserver = [nc addObserverForName:NSWindowDidChangeScreenNotification
                                               object:nsWin
                                                queue:mainQ
                                           usingBlock:handler];
        impl->profileObserver = [nc addObserverForName:NSWindowDidChangeScreenProfileNotification
                                                object:nsWin
                                                 queue:mainQ
                                            usingBlock:handler];
        impl->paramsObserver =
            [nc addObserverForName:NSApplicationDidChangeScreenParametersNotification
                            object:nil
                             queue:mainQ
                        usingBlock:handler];
        m_impl = std::move(impl);
    }
}

bool DisplayProfileObserver::isActive() const { return static_cast<bool>(m_impl); }

}  // namespace latent
