// Native controls for the animated Rust notch. All methods run on AppKit's main thread.
#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#import "placement.h"

typedef void (*NotchEvent)(int, double, double, const char *);
enum { Hover, Leave, Click, ToggleMode, Submit, Editing, Closed, Repaint };
static const double EditorLeft = 17, EditorRight = 52, EditorPad = 14;
static NSString *const PositionKey = @"PersonalNotchPositionV1";

@interface CommandPanel : NSPanel
@end
@implementation CommandPanel
- (BOOL)canBecomeKeyWindow { return YES; }
- (BOOL)canBecomeMainWindow { return NO; }
- (void)sendEvent:(NSEvent *)event {
    // A nonactivating panel has no guarantee of an application Edit menu.
    if (event.type == NSEventTypeKeyDown &&
        (event.modifierFlags & NSEventModifierFlagDeviceIndependentFlagsMask) == NSEventModifierFlagCommand) {
        NSDictionary *actions = @{@"v": @"paste:", @"a": @"selectAll:", @"c": @"copy:", @"x": @"cut:", @"z": @"undo:"};
        NSString *action = actions[event.charactersIgnoringModifiers.lowercaseString ?: @""];
        if (action && [self.firstResponder tryToPerform:NSSelectorFromString(action) with:nil]) return;
    }
    [super sendEvent:event];
}
@end

@interface PersonalNotchView : NSView <NSTextViewDelegate, NSWindowDelegate>
@property(nonatomic) NotchEvent emit;
@property(nonatomic) NSPoint down, origin;
@property(nonatomic) BOOL dragging, resetGesture;
@property(nonatomic, strong) NSDictionary *position;
@property(nonatomic, strong) NSButton *keyboard;
@property(nonatomic, strong) CommandPanel *editor;
@property(nonatomic, strong) NSTextView *field;
@property(nonatomic, strong) NSScrollView *scroll;
@property(nonatomic, strong) NSTextField *hint;
@property(nonatomic) BOOL editing;
- (void)alignEditor:(NSRect)rect screen:(NSScreen *)screen;
- (void)submit:(id)sender;
- (void)edit:(id)sender;
- (void)dismiss;
- (NSRect)place:(NSRect)original scale:(double *)scale;
@end

@implementation PersonalNotchView
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (BOOL)isFlipped { return YES; }
- (void)mouseMoved:(NSEvent *)event {
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    self.emit(Hover, p.x, p.y, NULL);
}
- (void)mouseExited:(NSEvent *)event { self.emit(Leave, 0, 0, NULL); }
- (void)rightMouseUp:(NSEvent *)event { self.emit(ToggleMode, 0, 0, NULL); }
- (void)mouseDown:(NSEvent *)event {
    self.dragging = NO;
    self.resetGesture = (event.modifierFlags & NSEventModifierFlagOption) != 0;
    if (self.resetGesture) {
        self.position = nil;
        [NSUserDefaults.standardUserDefaults removeObjectForKey:PositionKey];
        self.emit(Repaint, 0, 0, NULL);
        return;
    }
    self.down = NSEvent.mouseLocation;
    self.origin = self.window.frame.origin;
}
- (void)mouseDragged:(NSEvent *)event {
    if (self.resetGesture) return;
    NSPoint p = NSEvent.mouseLocation;
    double dx = p.x - self.down.x, dy = p.y - self.down.y;
    if (!self.dragging && hypot(dx, dy) < 4) return;
    self.dragging = YES;
    NSScreen *target = self.window.screen ?: NSScreen.screens.firstObject;
    for (NSScreen *screen in NSScreen.screens) {
        if (NSPointInRect(p, screen.frame)) { target = screen; break; }
    }
    if (!target) return;
    NSRect visible = target.visibleFrame;
    NSSize size = self.window.frame.size;
    double x = bua_snap(self.origin.x + dx, NSMinX(visible), NSMaxX(visible) - size.width);
    double y = bua_snap(self.origin.y + dy, NSMinY(visible), NSMaxY(visible) - size.height);
    double cx = x + size.width / 2, top = y + size.height;
    // Pin snapped edges even when the notch expands or collapses.
    if (x == NSMinX(visible)) cx = x;
    if (x + size.width == NSMaxX(visible)) cx = NSMaxX(visible);
    if (y == NSMinY(visible)) top = y;
    self.position = @{@"screen": target.deviceDescription[@"NSScreenNumber"] ?: @0,
                      @"x": @((cx - NSMinX(visible)) / MAX(1., visible.size.width)),
                      @"y": @((top - NSMinY(visible)) / MAX(1., visible.size.height))};
    [self.window setFrameOrigin:NSMakePoint(x, y)];
    [self alignEditor:self.window.frame screen:target];
}
- (void)mouseUp:(NSEvent *)event {
    if (self.resetGesture) { self.resetGesture = NO; return; }
    if (self.dragging) {
        self.dragging = NO;
        if (self.position) [NSUserDefaults.standardUserDefaults setObject:self.position forKey:PositionKey];
        self.emit(Repaint, 1, 0, NULL);
        return;
    }
    NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
    if (NSPointInRect(p, self.bounds)) self.emit(Click, p.x, p.y, NULL);
}

- (NSRect)place:(NSRect)rect scale:(double *)scale {
    NSScreen *screen = NSScreen.screens.firstObject;
    if (!screen) return rect;
    // Respect the display chosen by v5's pointer tracking until the user pins the notch.
    if (!self.position) {
        for (NSScreen *candidate in NSScreen.screens) {
            if (NSPointInRect(NSMakePoint(NSMidX(rect), NSMidY(rect)), candidate.frame)) {
                screen = candidate;
                break;
            }
        }
    }
    if (self.position) {
        for (NSScreen *candidate in NSScreen.screens) {
            if ([candidate.deviceDescription[@"NSScreenNumber"] isEqual:self.position[@"screen"]]) {
                screen = candidate;
                break;
            }
        }
        NSRect v = screen.visibleFrame;
        double cx = NSMinX(v) + [self.position[@"x"] doubleValue] * NSWidth(v);
        double top = NSMinY(v) + [self.position[@"y"] doubleValue] * NSHeight(v);
        rect.origin.x = bua_panel_x(cx, NSWidth(rect), NSMinX(v), NSMaxX(v));
        rect.origin.y = bua_panel_y(top, NSHeight(rect), NSMinY(v), NSMaxY(v));
    }
    *scale = screen.backingScaleFactor;
    self.window.hasShadow = self.position != nil;
    self.keyboard.frame = NSMakeRect(7, (MIN(36, NSHeight(rect)) - 22) / 2, 28, 22);
    [self alignEditor:rect screen:screen];
    return rect;
}

// Tall enough for all of the text, up to half of the screen. After that it scrolls.
- (double)editorHeight:(double)width screen:(NSRect)visible {
    NSTextContainer *box = self.field.textContainer;
    box.size = NSMakeSize(width - EditorLeft - EditorRight, CGFLOAT_MAX);
    [self.field.layoutManager ensureLayoutForTextContainer:box];
    double text = ceil(NSHeight([self.field.layoutManager usedRectForTextContainer:box]));
    return bua_clamp(text + EditorPad * 2, 48, MAX(48, NSHeight(visible) / 2));
}

- (void)alignEditor:(NSRect)rect screen:(NSScreen *)screen {
    if (!self.editing || !screen) return;
    NSRect v = screen.visibleFrame;
    double w = MIN(452, NSWidth(v) - 12), h = [self editorHeight:w screen:v];
    double x = bua_panel_x(NSMidX(rect), w, NSMinX(v), NSMaxX(v));
    double y = NSMinY(rect) - h - 5;
    if (y < NSMinY(v)) y = NSMaxY(rect) + 5;
    NSRect frame = NSMakeRect(x, bua_clamp(y, NSMinY(v), NSMaxY(v)-h), w, h);
    if (!NSEqualRects(frame, self.editor.frame)) [self.editor setFrame:frame display:YES];
}

- (void)makeEditor {
    self.editor = [[CommandPanel alloc] initWithContentRect:NSMakeRect(0, 0, 452, 48)
        styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
        backing:NSBackingStoreBuffered defer:NO];
    self.editor.title = @"Type a BUA Dive command";
    self.editor.releasedWhenClosed = NO;
    self.editor.hidesOnDeactivate = NO;
    self.editor.level = self.window.level + 1;
    self.editor.collectionBehavior = self.window.collectionBehavior;
    self.editor.opaque = NO;
    self.editor.backgroundColor = NSColor.clearColor;
    self.editor.hasShadow = YES;
    self.editor.delegate = self;
    self.editor.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
    NSView *box = self.editor.contentView;
    box.wantsLayer = YES;
    box.layer.backgroundColor = [NSColor colorWithWhite:0.055 alpha:0.99].CGColor;
    box.layer.cornerRadius = 20;
    box.layer.borderWidth = 1;
    box.layer.borderColor = [NSColor colorWithWhite:1 alpha:0.16].CGColor;
    NSRect area = NSInsetRect(box.bounds, 0, EditorPad);
    area.origin.x = EditorLeft;
    area.size.width -= EditorLeft + EditorRight;
    self.scroll = [[NSScrollView alloc] initWithFrame:area];
    self.scroll.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    self.scroll.drawsBackground = NO;
    self.scroll.hasVerticalScroller = YES;
    self.scroll.autohidesScrollers = YES;
    self.scroll.scrollerStyle = NSScrollerStyleOverlay;
    self.field = [[NSTextView alloc] initWithFrame:self.scroll.contentView.bounds];
    self.field.autoresizingMask = NSViewWidthSizable;
    self.field.verticallyResizable = YES;
    self.field.horizontallyResizable = NO;
    self.field.maxSize = NSMakeSize(CGFLOAT_MAX, CGFLOAT_MAX);
    self.field.textContainer.widthTracksTextView = YES;
    self.field.textContainer.lineFragmentPadding = 0;
    self.field.textContainerInset = NSZeroSize;
    self.field.drawsBackground = NO;
    self.field.richText = NO;
    self.field.allowsUndo = YES;
    self.field.font = [NSFont systemFontOfSize:15];
    self.field.textColor = NSColor.whiteColor;
    self.field.insertionPointColor = NSColor.whiteColor;
    // Commands may hold names, paths and code, so type exactly what was typed.
    self.field.automaticQuoteSubstitutionEnabled = NO;
    self.field.automaticDashSubstitutionEnabled = NO;
    self.field.automaticTextReplacementEnabled = NO;
    self.field.automaticSpellingCorrectionEnabled = NO;
    self.field.delegate = self;
    [self.field setAccessibilityLabel:@"Command"];
    self.scroll.documentView = self.field;
    [box addSubview:self.scroll];
    self.hint = [NSTextField labelWithString:@"Type a command…"];
    self.hint.font = self.field.font;
    self.hint.textColor = [NSColor colorWithWhite:1 alpha:0.42];
    self.hint.frame = NSMakeRect(EditorLeft - 2, NSHeight(box.bounds) - EditorPad - 19, 300, 20);
    self.hint.autoresizingMask = NSViewMinYMargin;
    [box addSubview:self.hint];
    NSButton *send = [NSButton buttonWithImage:[NSImage imageWithSystemSymbolName:@"arrow.up.circle.fill"
        accessibilityDescription:@"Send command"] target:self action:@selector(submit:)];
    send.bordered = NO;
    send.frame = NSMakeRect(411, 9, 30, 30);
    send.autoresizingMask = NSViewMinXMargin | NSViewMaxYMargin;
    send.imageScaling = NSImageScaleProportionallyUpOrDown;
    send.contentTintColor = [NSColor colorWithRed:0.54 green:0.77 blue:1 alpha:1];
    [box addSubview:send];
}
- (void)edit:(id)sender {
    if (self.editing) { [self dismiss]; return; }
    if (!self.editor) [self makeEditor];
    self.editing = YES;
    self.emit(Editing, 0, 0, NULL);
    [self alignEditor:self.window.frame screen:self.window.screen ?: NSScreen.screens.firstObject];
    [self.editor makeKeyAndOrderFront:nil];
    [self.editor makeFirstResponder:self.field];
}
- (void)dismiss {
    if (!self.editing) return;
    self.editing = NO;
    [self.editor orderOut:nil];
    self.field.string = @"";
    [self.field.undoManager removeAllActions];
    self.hint.hidden = NO;
    self.emit(Closed, 0, 0, NULL);
}
- (void)windowDidResignKey:(NSNotification *)note { [self dismiss]; }
- (void)textDidChange:(NSNotification *)note {
    self.hint.hidden = self.field.string.length > 0;
    [self alignEditor:self.window.frame screen:self.window.screen ?: NSScreen.screens.firstObject];
    [self.field scrollRangeToVisible:self.field.selectedRange];
}
- (BOOL)textView:(NSTextView *)view doCommandBySelector:(SEL)selector {
    if (selector == @selector(cancelOperation:) || selector == @selector(complete:)) { [self dismiss]; return YES; }
    if (selector == @selector(insertNewline:) && !view.hasMarkedText) {
        // Shift+Return starts a new line. Option+Return does too, through its own selector.
        if (NSApp.currentEvent.type == NSEventTypeKeyDown &&
            (NSApp.currentEvent.modifierFlags & NSEventModifierFlagShift)) return NO;
        [self submit:nil];
        return YES;
    }
    return NO;
}
- (void)submit:(id)sender {
    if (!self.editing) return;
    NSString *text = [self.field.string stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    if (!text.length) { NSBeep(); return; }
    [self dismiss];
    self.emit(Submit, 0, 0, text.UTF8String);
}
@end

static __weak PersonalNotchView *current;
void bua_attach(NSPanel *panel, NotchEvent emit) {
    PersonalNotchView *view = [[PersonalNotchView alloc] initWithFrame:panel.contentView.bounds];
    view.emit = emit;
    view.position = [NSUserDefaults.standardUserDefaults dictionaryForKey:PositionKey];
    view.wantsLayer = YES;
    view.toolTip = @"Drag to move · Option-click to dock · Right-click for details";
    [view addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect
        options:NSTrackingMouseMoved | NSTrackingMouseEnteredAndExited | NSTrackingActiveAlways | NSTrackingInVisibleRect
        owner:view userInfo:nil]];
    view.keyboard = [NSButton buttonWithImage:[NSImage imageWithSystemSymbolName:@"keyboard"
        accessibilityDescription:@"Type a command"] target:view action:@selector(edit:)];
    view.keyboard.bordered = NO;
    view.keyboard.contentTintColor = [NSColor colorWithRed:0.55 green:0.76 blue:1 alpha:1];
    view.keyboard.toolTip = @"Type a command (⌥⇧T)";
    [view addSubview:view.keyboard];
    panel.contentView = view;
    panel.ignoresMouseEvents = NO;
    current = view;
    if (view.position) emit(Repaint, 1, 0, NULL);
}
void bua_place(NSRect *rect, double *scale) {
    if (current) *rect = [current place:*rect scale:scale];
}
void bua_edit(void) { [current edit:nil]; }
void bua_dismiss(void) { [current dismiss]; }
