// A display-sized picture behind GPUI for each monitor. Moving the window
// only repositions layers. Image decoding and filtering run on a worker.
#import <AppKit/AppKit.h>
#import <CoreImage/CoreImage.h>
#import <ImageIO/ImageIO.h>
#import <QuartzCore/QuartzCore.h>

static size_t appearanceIndex(CGImageSourceRef source, BOOL dark) {
    if (CGImageSourceGetCount(source) > 1) {
        CGImageMetadataRef metadata = CGImageSourceCopyMetadataAtIndex(source, 0, NULL);
        if (metadata) {
            NSString *encoded = CFBridgingRelease(
                CGImageMetadataCopyStringValueWithPath(metadata, NULL, CFSTR("apple_desktop:apr")));
            CFRelease(metadata);
            NSData *data = encoded ? [[NSData alloc] initWithBase64EncodedString:encoded options:0] : nil;
            id choices = data ? [NSPropertyListSerialization propertyListWithData:data
                                                                          options:0
                                                                           format:nil
                                                                            error:nil]
                              : nil;
            if ([choices isKindOfClass:NSDictionary.class]) {
                id index = choices[dark ? @"d" : @"l"];
                if ([index isKindOfClass:NSNumber.class] &&
                    [index unsignedIntegerValue] < CGImageSourceGetCount(source))
                    return [index unsignedIntegerValue];
            }
        }
    }
    return CGImageSourceGetPrimaryImageIndex(source);
}

static id wallpaperImage(NSURL *url, NSDictionary *options, CGSize size, CGFloat scale, CGFloat blur,
                         BOOL dark, CIColor *fill) {
    CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)url, NULL);
    if (!source)
        return nil;
    size_t index = appearanceIndex(source, dark);
    NSDictionary *properties = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, index, NULL));
    NSDictionary *thumbnail = @{
        (id)kCGImageSourceCreateThumbnailFromImageAlways : @YES,
        (id)kCGImageSourceCreateThumbnailWithTransform : @YES,
        (id)kCGImageSourceThumbnailMaxPixelSize : @(ceil(MAX(size.width, size.height) * scale * 2))
    };
    CGImageRef cg = CGImageSourceCreateThumbnailAtIndex(source, index, (__bridge CFDictionaryRef)thumbnail);
    CFRelease(source);
    if (!cg)
        return nil;
    CIImage *image = [CIImage imageWithCGImage:cg];
    CGImageRelease(cg);
    CGSize sourceSize = image.extent.size;
    CGRect screen = CGRectMake(0, 0, round(size.width * scale), round(size.height * scale));
    CGFloat x = screen.size.width / sourceSize.width, y = screen.size.height / sourceSize.height;
    NSNumber *scaling = options[NSWorkspaceDesktopImageScalingKey];
    switch (scaling ? scaling.integerValue : NSImageScaleProportionallyUpOrDown) {
    case NSImageScaleAxesIndependently:
        break;
    case NSImageScaleNone: {
        BOOL rotated = [properties[(id)kCGImagePropertyOrientation] integerValue] >= 5;
        CGFloat width =
            [properties[rotated ? (id)kCGImagePropertyPixelHeight : (id)kCGImagePropertyPixelWidth]
                doubleValue];
        x = y = width * scale / sourceSize.width;
        break;
    }
    default: {
        NSNumber *clip = options[NSWorkspaceDesktopImageAllowClippingKey];
        // Modern macOS returns an empty dictionary for its default Fill Screen.
        x = y = (clip ? clip.boolValue : !scaling) ? MAX(x, y) : MIN(x, y);
    }
    }
    image = [image imageByApplyingTransform:CGAffineTransformMake(
                                                x, 0, 0, y, (screen.size.width - sourceSize.width * x) / 2,
                                                (screen.size.height - sourceSize.height * y) / 2)];
    image =
        [[image imageByCompositingOverImage:[CIImage imageWithColor:fill]] imageByCroppingToRect:screen];
    if (blur > 0)
        image = [[image imageByClampingToExtent] imageByApplyingGaussianBlurWithSigma:blur * scale];
    static CIContext *context;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
      context = [CIContext contextWithOptions:@{kCIContextCacheIntermediates : @NO}];
    });
    return CFBridgingRelease([context createCGImage:image fromRect:screen]);
}

@interface HALWallpaperView : NSView
@property CGFloat radius;
@property NSMutableDictionary<NSNumber *, CALayer *> *tiles;
@property NSMutableDictionary<NSNumber *, NSArray *> *keys;
@property NSOperationQueue *queue;
@end

@implementation HALWallpaperView
- (NSView *)hitTest:(NSPoint)point {
    return nil;
}

- (void)viewDidMoveToWindow {
    [super viewDidMoveToWindow];
    NSNotificationCenter *app = NSNotificationCenter.defaultCenter;
    NSNotificationCenter *workspace = NSWorkspace.sharedWorkspace.notificationCenter;
    NSDistributedNotificationCenter *distributed = NSDistributedNotificationCenter.defaultCenter;
    for (NSNotificationCenter *center in @[ app, workspace, distributed ])
        [center removeObserver:self];
    [self.queue cancelAllOperations];
    if (!self.window)
        return;
    self.queue = [NSOperationQueue new];
    self.queue.maxConcurrentOperationCount = 1;
    self.queue.qualityOfService = NSQualityOfServiceUserInitiated;
    self.tiles = [NSMutableDictionary new];
    self.keys = [NSMutableDictionary new];
    self.layer.backgroundColor = NSColor.blackColor.CGColor;
    self.layer.masksToBounds = YES;
    for (NSString *event in @[ NSWindowDidMoveNotification, NSWindowDidResizeNotification ])
        [app addObserver:self selector:@selector(position:) name:event object:self.window];
    for (NSString *event in
         @[ NSApplicationDidChangeScreenParametersNotification, NSApplicationDidBecomeActiveNotification ])
        [app addObserver:self selector:@selector(reload:) name:event object:nil];
    [workspace addObserver:self
                  selector:@selector(reload:)
                      name:NSWorkspaceActiveSpaceDidChangeNotification
                    object:nil];
    [distributed addObserver:self selector:@selector(reload:) name:@"com.apple.desktop" object:nil];
    [self reload:nil];
}

- (void)viewDidChangeEffectiveAppearance {
    [super viewDidChangeEffectiveAppearance];
    if (self.window && self.queue)
        [self reload:nil];
}

- (void)position:(NSNotification *)note {
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    for (NSScreen *screen in NSScreen.screens) {
        CALayer *tile = self.tiles[screen.deviceDescription[@"NSScreenNumber"]];
        NSRect windowRect = [self.window convertRectFromScreen:screen.frame];
        tile.frame = [self convertRect:windowRect fromView:nil];
    }
    [CATransaction commit];
}

- (void)reload:(NSNotification *)note {
    BOOL dark = [[NSApp.effectiveAppearance
        bestMatchFromAppearancesWithNames:@[ NSAppearanceNameAqua, NSAppearanceNameDarkAqua ]]
        isEqual:NSAppearanceNameDarkAqua];
    NSMutableSet *removed = [NSMutableSet setWithArray:self.tiles.allKeys];
    for (NSScreen *screen in NSScreen.screens) {
        NSNumber *display = screen.deviceDescription[@"NSScreenNumber"];
        [removed removeObject:display];
        CALayer *tile = self.tiles[display];
        if (!tile) {
            tile = [CALayer layer];
            tile.actions = @{@"contents" : NSNull.null, @"backgroundColor" : NSNull.null};
            [self.layer addSublayer:tile];
            self.tiles[display] = tile;
        }
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        NSURL *url = [workspace desktopImageURLForScreen:screen];
        NSDictionary *options = [workspace desktopImageOptionsForScreen:screen] ?: @{};
        NSSize size = screen.frame.size;
        CGFloat blur = self.radius;
        CGFloat scale = blur > 0 ? MIN(1., 4. / blur) : screen.backingScaleFactor;
        NSArray *key =
            @[ url ?: NSNull.null, options, [NSValue valueWithSize:size], @(blur), @(scale), @(dark) ];
        NSArray *previous = self.keys[display];
        if ([previous isEqual:key])
            continue;
        self.keys[display] = key;
        NSColor *color =
            [options[NSWorkspaceDesktopImageFillColorKey] colorUsingColorSpace:NSColorSpace.sRGBColorSpace]
                ?: NSColor.blackColor;
        tile.backgroundColor = color.CGColor;
        // Keep the old blur visible while the new radius is rendering.
        if (![previous.firstObject isEqual:key.firstObject])
            tile.contents = nil;
        if (!url.isFileURL)
            continue;
        CIColor *fill = [CIColor colorWithCGColor:color.CGColor];
        __weak HALWallpaperView *owner = self;
        [self.queue addOperationWithBlock:^{
          id image = wallpaperImage(url, options, size, scale, blur, dark, fill);
          [[NSOperationQueue mainQueue] addOperationWithBlock:^{
            HALWallpaperView *view = owner;
            if (view.window && view.keys[display] == key) {
                view.tiles[display].contents = image;
                if (!image)
                    [view.keys removeObjectForKey:display];
            }
          }];
        }];
    }
    for (NSNumber *display in removed) {
        [self.tiles[display] removeFromSuperlayer];
        [self.tiles removeObjectForKey:display];
        [self.keys removeObjectForKey:display];
    }
    [self position:nil];
}
@end

void hal_set_wallpaper(NSView *gpui, double radius) {
    NSView *parent = gpui.superview;
    for (NSView *view in parent.subviews) {
        if (![view isKindOfClass:HALWallpaperView.class])
            continue;
        HALWallpaperView *wallpaper = (HALWallpaperView *)view;
        if (radius < 0)
            [wallpaper removeFromSuperview];
        else {
            wallpaper.radius = radius;
            [wallpaper.queue cancelAllOperations];
            [wallpaper reload:nil];
        }
        return;
    }
    if (radius < 0)
        return;
    HALWallpaperView *view = [[HALWallpaperView alloc] initWithFrame:parent.bounds];
    view.wantsLayer = YES;
    view.radius = radius;
    view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    [parent addSubview:view positioned:NSWindowBelow relativeTo:gpui];
}
