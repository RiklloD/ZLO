// SVG by AppKit (which hands it to the system's own drawer), AVIF and HEIC by ImageIO.
#import <AppKit/AppKit.h>
#import <ImageIO/ImageIO.h>
#include <sandbox.h>
#include "pictures.h"

// An empty canvas of `w` by `h` pixels in sRGB.
static CGContextRef canvas(uint32_t w, uint32_t h) {
  CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGContextRef c = CGBitmapContextCreate(NULL, w, h, 8, (size_t)w * 4u, srgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
  CGColorSpaceRelease(srgb);
  return c;
}

static int kept(CGContextRef c, uint32_t w, uint32_t h, ZloPicture *out) {
  const uint8_t *from = CGBitmapContextGetData(c);
  size_t row = CGBitmapContextGetBytesPerRow(c);
  uint8_t *rgba = from ? malloc((size_t)w * h * 4u) : NULL;
  if (!rgba) return ZLO_PIC_TOO_MUCH;
  for (uint32_t y = 0; y < h; y++) for (uint32_t x = 0; x < w; x++) {
    const uint8_t *p = from + y * row + 4u * x;
    zlo_picture_straight(rgba + ((size_t)y * w + x) * 4u, p[0], p[1], p[2], p[3]);
  }
  out->rgba = rgba;
  out->w = w;
  out->h = h;
  return ZLO_PIC_READ;
}

int zlo_picture_draw(const uint8_t *data, size_t len, uint32_t most, ZloPicture *out) {
  @autoreleasepool {
    NSImage *svg = [[NSImage alloc] initWithData:[NSData dataWithBytes:data length:len]];
    if (!svg) return ZLO_PIC_REFUSED;
    NSSize own = svg.size;
    if (!(own.width > 0) || !(own.height > 0) || own.width > 1e7 || own.height > 1e7) return ZLO_PIC_REFUSED;
    uint32_t w, h;
    zlo_picture_fit(own.width, own.height, most, &w, &h);
    CGContextRef c = canvas(w, h);
    if (!c) return ZLO_PIC_TOO_MUCH;
    NSGraphicsContext *to = [NSGraphicsContext graphicsContextWithCGContext:c flipped:NO];
    [NSGraphicsContext saveGraphicsState];
    NSGraphicsContext.currentContext = to;
    [svg drawInRect:NSMakeRect(0, 0, w, h) fromRect:NSZeroRect operation:NSCompositingOperationSourceOver fraction:1.0];
    [NSGraphicsContext restoreGraphicsState];
    int came = kept(c, w, h, out);
    CGContextRelease(c);
    out->own_w = (float)own.width;
    out->own_h = (float)own.height;
    return came;
  }
}

int zlo_picture_photo(const uint8_t *data, size_t len, ZloPicture *out) {
  @autoreleasepool {
    NSData *bytes = [NSData dataWithBytes:data length:len];
    CGImageSourceRef from = CGImageSourceCreateWithData((__bridge CFDataRef)bytes, NULL);
    if (!from) return ZLO_PIC_REFUSED;
    // A system before macOS 13 reads no AVIF.
    int came = CGImageSourceGetCount(from) ? ZLO_PIC_REFUSED : ZLO_PIC_NO_LIBRARY;
    NSDictionary *says = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(from, 0, NULL));
    double w = [says[(__bridge id)kCGImagePropertyPixelWidth] doubleValue], h = [says[(__bridge id)kCGImagePropertyPixelHeight] doubleValue];
    if (w > 0 && h > 0 && w <= ZLO_PIC_SIDE && h <= ZLO_PIC_SIDE && w * h <= ZLO_PIC_PIXELS) {
      // The whole of it, turned as the file says it is to be seen.
      NSDictionary *how = @{ (__bridge id)kCGImageSourceCreateThumbnailFromImageAlways : @YES,
                             (__bridge id)kCGImageSourceCreateThumbnailWithTransform : @YES,
                             (__bridge id)kCGImageSourceThumbnailMaxPixelSize : @(MAX(w, h)) };
      CGImageRef img = CGImageSourceCreateThumbnailAtIndex(from, 0, (__bridge CFDictionaryRef)how);
      if (img) {
        uint32_t pw = (uint32_t)CGImageGetWidth(img), ph = (uint32_t)CGImageGetHeight(img);
        CGContextRef c = canvas(pw, ph);
        if (c) {
          CGContextDrawImage(c, CGRectMake(0, 0, pw, ph), img);
          came = kept(c, pw, ph, out);
          CGContextRelease(c);
        }
        CGImageRelease(img);
      }
    }
    CFRelease(from);
    return came;
  }
}

// No connection, no program, no file written. In a sandbox already (`dev/apart`) this changes nothing.
void zlo_picture_shed(void) {
  char *why = NULL;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
  if (sandbox_init("(version 1)(allow default)(deny network*)(deny process-exec*)(deny file-write*)", 0, &why) != 0) sandbox_free_error(why);
#pragma clang diagnostic pop
}
