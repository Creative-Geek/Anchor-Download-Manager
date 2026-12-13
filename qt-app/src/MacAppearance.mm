#include "MacAppearance.h"

#import <AppKit/AppKit.h>

namespace MacAppearance {

void apply(Kind kind)
{
    NSApplication *app = NSApp;
    if (app == nil) {
        return;
    }

    switch (kind) {
    case Kind::Light:
        app.appearance = [NSAppearance appearanceNamed:NSAppearanceNameAqua];
        break;
    case Kind::Dark:
        app.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
        break;
    case Kind::System:
        // nil is "follow the desktop", which is what the app shows as "Follow the system".
        app.appearance = nil;
        break;
    }
}

} // namespace MacAppearance
