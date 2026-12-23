// What ImageMagick does for `dev/snap` on Linux, with what macOS brings: `pictures A B JOINED` puts B to
// the right of A in one picture and prints how far apart the two are (root mean square, 0 to 1).
// `dev/snap` builds it into build/ when it is missing or old.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>

typedef struct { size_t w, h; uint8_t *px; } Picture;

static Picture load(const char *path) {
  NSURL *url = [NSURL fileURLWithPath:@(path)];
  CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)url, NULL);
  CGImageRef image = source ? CGImageSourceCreateImageAtIndex(source, 0, NULL) : NULL;
  if (!image) { fprintf(stderr, "cannot read %s\n", path); exit(1); }
  Picture p = {CGImageGetWidth(image), CGImageGetHeight(image), NULL};
  p.px = calloc(p.h, p.w * 4);
  // In the picture's own colours, so nothing is converted on the way.
  CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
  CGContextRef on = CGBitmapContextCreate(p.px, p.w, p.h, 8, p.w * 4, space, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
  CGImageRef plain = CGImageCreateCopyWithColorSpace(image, space);
  CGContextDrawImage(on, CGRectMake(0, 0, p.w, p.h), plain ?: image);
  CGContextRelease(on);
  return p;
}

int main(int argc, char **argv) {
  @autoreleasepool {
    if (argc < 4) { fprintf(stderr, "pictures A B JOINED\n"); return 2; }
    Picture a = load(argv[1]), b = load(argv[2]);
    size_t w = a.w + b.w, h = MAX(a.h, b.h);
    uint8_t *px = calloc(h, w * 4);
    for (size_t y = 0; y < a.h; y++) memcpy(px + y * w * 4, a.px + y * a.w * 4, a.w * 4);
    for (size_t y = 0; y < b.h; y++) memcpy(px + (y * w + a.w) * 4, b.px + y * b.w * 4, b.w * 4);
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef on = CGBitmapContextCreate(px, w, h, 8, w * 4, space, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
    CGImageRef joined = CGBitmapContextCreateImage(on);
    CGImageDestinationRef to = CGImageDestinationCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:@(argv[3])], CFSTR("public.png"), 1, NULL);
    CGImageDestinationAddImage(to, joined, NULL);
    if (!CGImageDestinationFinalize(to)) { fprintf(stderr, "cannot write %s\n", argv[3]); return 1; }
    if (a.w != b.w || a.h != b.h) { printf("%zux%zu beside %zux%zu\n", a.w, a.h, b.w, b.h); return 0; }
    double sum = 0;
    for (size_t i = 0; i < a.w * a.h * 4; i++) if (i % 4 != 3) { double d = (a.px[i] - b.px[i]) / 255.0; sum += d * d; }
    printf("%.4f\n", sqrt(sum / (double)(a.w * a.h * 3)));
  }
  return 0;
}
