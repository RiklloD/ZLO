// SVG by AppKit (which hands it to the system's own drawer), AVIF and HEIC by ImageIO.
//
// The system's drawer reads a style sheet in part: `.bar` and `g .bar`, but neither `rect.bar`, `.bar.last`, `g > rect`
// nor `!important`, and it passes over what it cannot read, so a chart comes out in the wrong colours or black. And
// where a picture is not inside the file it paints a red box. `in_order` hands it a drawing without either: every
// rule's lines stand in the `style` of the elements they are for, and links to other files and computers are gone.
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

// ── a style sheet, written into the elements ─────────────────────────────

// More rules than any drawing worth showing has, and more characters than a sheet writes into one. macOS bounds a
// process's time and not its memory, and a long rule for many elements is short in the file.
#define MOST_RULES 2000u
#define MOST_WRITTEN (16u << 20)
// Where an element's lines are gathered until all rules are read.
static NSString *const SHEET = @"zlo-sheet", *const URGENT = @"zlo-urgent";

static NSCharacterSet *blank(void) { return NSCharacterSet.whitespaceAndNewlineCharacterSet; }
static NSString *trimmed(NSString *s) { return [s stringByTrimmingCharactersInSet:blank()]; }

// One step of a selector (`rect.bar[x=y]:first-child`) as a test on an element in XPath, and what it weighs. nil for what
// is not known here: such a rule is for nobody, as in a browser that does not know it.
static NSString *step_test(NSString *step, NSUInteger *weight) {
  static NSRegularExpression *parts;
  if (!parts) parts = [NSRegularExpression regularExpressionWithPattern:@"\\G(?:(\\*)|([\\w-]+)|\\.([\\w-]+)|#([\\w-]+)|\\[\\s*([\\w-]+)\\s*(?:(~?=)\\s*(?:\"([^\"']*)\"|'([^\"']*)'|([\\w-]+))\\s*)?\\]|:(first-child|last-child|nth-child\\(\\s*(?:(\\d{1,6})|(odd|even))\\s*\\)))" options:0 error:NULL];
  NSMutableString *test = [NSMutableString stringWithString:@"*"];
  NSUInteger at = 0;
  while (at < step.length) {
    NSTextCheckingResult *m = [parts firstMatchInString:step options:0 range:NSMakeRange(at, step.length - at)];
    if (!m || !m.range.length) return nil;
    NSString *(^part)(NSUInteger) = ^NSString *(NSUInteger i) { NSRange r = [m rangeAtIndex:i]; return r.location == NSNotFound ? nil : [step substringWithRange:r]; };
    NSString *s;
    if ((s = part(1)) || (s = part(2))) {
      if (at) return nil;  // A type stands first.
      if (part(2)) { [test appendFormat:@"[local-name()='%@']", s]; *weight += 1; }
    } else if ((s = part(3))) { [test appendFormat:@"[contains(concat(' ',normalize-space(@class),' '),' %@ ')]", s]; *weight += 1000; }
    else if ((s = part(4))) { [test appendFormat:@"[@id='%@']", s]; *weight += 1000000; }
    else if ((s = part(5))) {
      NSString *is = part(7) ?: part(8) ?: part(9);
      if (!is) [test appendFormat:@"[@%@]", s];
      else if ([part(6) isEqual:@"="]) [test appendFormat:@"[@%@='%@']", s, is];
      else [test appendFormat:@"[contains(concat(' ',normalize-space(@%@),' '),' %@ ')]", s, is];
      *weight += 1000;
    } else {
      if ([part(10) isEqual:@"first-child"]) [test appendString:@"[not(preceding-sibling::*)]"];
      else if ([part(10) isEqual:@"last-child"]) [test appendString:@"[not(following-sibling::*)]"];
      else if (part(11)) [test appendFormat:@"[count(preceding-sibling::*)=%ld]", (long)part(11).integerValue - 1];
      else [test appendFormat:@"[count(preceding-sibling::*) mod 2=%d]", [part(12) isEqual:@"even"]];
      *weight += 1000;
    }
    at = NSMaxRange(m.range);
  }
  return at ? test : nil;
}

// A selector without commas as a path to the elements it is for, or nil.
static NSString *path_of(NSString *selector, NSUInteger *weight) {
  static NSRegularExpression *joints;
  if (!joints) joints = [NSRegularExpression regularExpressionWithPattern:@"\\s*([>+~])\\s*(?![^\\[]*\\])|\\s+(?![^\\[(]*[\\])])" options:0 error:NULL];
  NSMutableString *path = [NSMutableString stringWithString:@"//"];
  NSUInteger from = 0;
  *weight = 0;
  for (NSTextCheckingResult *m in [joints matchesInString:selector options:0 range:NSMakeRange(0, selector.length)]) {
    NSString *test = step_test([selector substringWithRange:NSMakeRange(from, m.range.location - from)], weight);
    if (!test) return nil;
    NSRange sign = [m rangeAtIndex:1];
    unichar by = sign.location == NSNotFound ? ' ' : [selector characterAtIndex:sign.location];
    [path appendFormat:@"%@%@", test, by == '>' ? @"/" : by == '+' ? @"/following-sibling::*[1]/self::" : by == '~' ? @"/following-sibling::" : @"//"];
    from = NSMaxRange(m.range);
  }
  NSString *last = step_test([selector substringFromIndex:from], weight);
  if (!last) return nil;
  [path appendString:last];
  return path;
}

// The lines of a rule in two: those that say `!important`, without the word, and the others. A `;` in quotes or
// brackets (a picture written into the rule) ends no line.
static void sorted_lines(NSString *lines, NSMutableString *usual, NSMutableString *urgent) {
  static NSRegularExpression *each, *important;
  if (!each) {
    each = [NSRegularExpression regularExpressionWithPattern:@"(?:[^;\"'(]++|\"[^\"]*+\"|'[^']*+'|\\([^)]*+\\))++" options:0 error:NULL];
    important = [NSRegularExpression regularExpressionWithPattern:@"\\s*!\\s*important\\s*$" options:NSRegularExpressionCaseInsensitive error:NULL];
  }
  for (NSTextCheckingResult *m in [each matchesInString:lines options:0 range:NSMakeRange(0, lines.length)]) {
    NSString *line = trimmed([lines substringWithRange:m.range]);
    if (!line.length) continue;
    NSString *said = [important stringByReplacingMatchesInString:line options:0 range:NSMakeRange(0, line.length) withTemplate:@""];
    [said.length == line.length ? usual : urgent appendFormat:@"%@;", said];
  }
}

static void put(NSXMLElement *e, NSString *name, NSString *value) {
  [e removeAttributeForName:name];
  if (value.length) [e addAttribute:[NSXMLNode attributeWithName:name stringValue:value]];
}

// Whether all of it was written.
static BOOL spread(NSXMLDocument *doc, NSString *css) {
  css = [css stringByReplacingOccurrencesOfString:@"/\\*[\\s\\S]*?\\*/" withString:@" " options:NSRegularExpressionSearch range:NSMakeRange(0, css.length)];
  NSMutableArray<NSArray *> *rules = [NSMutableArray array];
  NSScanner *in = [NSScanner scannerWithString:css];
  in.charactersToBeSkipped = nil;
  while (!in.atEnd && rules.count < MOST_RULES) {
    NSString *head = @"", *body = @"";
    [in scanUpToCharactersFromSet:[NSCharacterSet characterSetWithCharactersInString:@"{;"] intoString:&head];
    if ([in scanString:@";" intoString:NULL]) continue;  // `@import` and its like ask for another file.
    if (![in scanString:@"{" intoString:NULL]) break;
    head = trimmed(head);
    if ([head hasPrefix:@"@"]) {
      // For print, for another width, a face from elsewhere: the whole block, with the blocks in it.
      for (int deep = 1; deep && !in.atEnd;) {
        [in scanUpToCharactersFromSet:[NSCharacterSet characterSetWithCharactersInString:@"{}"] intoString:NULL];
        if ([in scanString:@"{" intoString:NULL]) deep++;
        else if ([in scanString:@"}" intoString:NULL]) deep--;
      }
      continue;
    }
    [in scanUpToString:@"}" intoString:&body];
    [in scanString:@"}" intoString:NULL];
    for (NSString *one in [head componentsSeparatedByString:@","]) {
      NSUInteger weight;
      NSString *path = path_of(trimmed(one), &weight);
      if (path && one.length < 1000 && rules.count < MOST_RULES) [rules addObject:@[ @(weight), path, body ]];
    }
  }
  // The heavier one is said later, and of two that weigh the same the one further down.
  [rules sortWithOptions:NSSortStable usingComparator:^NSComparisonResult(NSArray *a, NSArray *b) { return [a[0] compare:b[0]]; }];
  NSUInteger written = 0;
  for (NSArray *rule in rules) @autoreleasepool {
    NSMutableString *usual = [NSMutableString string], *urgent = [NSMutableString string];
    sorted_lines(rule[2], usual, urgent);
    for (NSXMLElement *e in [doc nodesForXPath:rule[1] error:NULL]) {
      NSString *before = [e attributeForName:SHEET].stringValue ?: @"", *over = [e attributeForName:URGENT].stringValue ?: @"";
      written += before.length + usual.length + over.length + urgent.length;
      if (written > MOST_WRITTEN) return NO;
      if (usual.length) put(e, SHEET, [before stringByAppendingString:usual]);
      if (urgent.length) put(e, URGENT, [over stringByAppendingString:urgent]);
    }
  }
  return YES;
}

// The drawing as the system's drawer reads it whole, or as it came where it is not quite in order. One that names
// entities stays as it came: a few lines of them can stand for gigabytes, which the drawer refuses and this parser builds.
static NSData *in_order(NSData *came) {
  if ([came rangeOfData:[@"<!ENTITY" dataUsingEncoding:NSASCIIStringEncoding] options:0 range:NSMakeRange(0, came.length)].location != NSNotFound) return came;
  NSXMLDocument *doc = [[NSXMLDocument alloc] initWithData:came options:NSXMLNodePreserveWhitespace | NSXMLNodePreserveCDATA | NSXMLNodeLoadExternalEntitiesNever error:NULL];
  if (!doc) return came;
  NSArray *elsewhere = [doc nodesForXPath:@"//*[local-name()='image' or local-name()='feImage'][not(@*[local-name()='href'][starts-with(normalize-space(.),'data:') or starts-with(normalize-space(.),'#')])]" error:NULL];
  NSArray *sheets = [doc nodesForXPath:@"//*[local-name()='style']" error:NULL];
  NSArray *own = [doc nodesForXPath:@"//*[contains(@style,'!')]" error:NULL];
  if (!elsewhere.count && !sheets.count && !own.count) return came;
  for (NSXMLNode *n in elsewhere) [n detach];
  NSMutableString *css = [NSMutableString string];
  for (NSXMLNode *n in sheets) { [css appendFormat:@"%@\n", n.stringValue]; [n detach]; }
  if (!spread(doc, css)) return came;
  for (NSXMLElement *e in [doc nodesForXPath:[NSString stringWithFormat:@"//*[@%@ or @%@ or contains(@style,'!')]", SHEET, URGENT] error:NULL]) {
    // What the element says of itself goes over the sheet, and what is urgent over both.
    NSMutableString *usual = [NSMutableString string], *urgent = [NSMutableString string];
    sorted_lines([e attributeForName:@"style"].stringValue ?: @"", usual, urgent);
    NSString *all = [NSString stringWithFormat:@"%@%@%@%@", [e attributeForName:SHEET].stringValue ?: @"", usual, [e attributeForName:URGENT].stringValue ?: @"", urgent];
    put(e, SHEET, nil);
    put(e, URGENT, nil);
    put(e, @"style", all);
  }
  return doc.XMLData ?: came;
}

int zlo_picture_draw(const uint8_t *data, size_t len, uint32_t most, ZloPicture *out) {
  @autoreleasepool {
    NSData *came = [NSData dataWithBytes:data length:len];
    // The drawer looks first: what it refuses is not worth a second reading.
    if (![[NSImage alloc] initWithData:came]) return ZLO_PIC_REFUSED;
    NSImage *svg = [[NSImage alloc] initWithData:in_order(came)];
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
    int read = kept(c, w, h, out);
    CGContextRelease(c);
    out->own_w = (float)own.width;
    out->own_h = (float)own.height;
    return read;
  }
}

int zlo_picture_photo(const uint8_t *data, size_t len, ZloPicture *out) {
  @autoreleasepool {
    NSData *bytes = [NSData dataWithBytes:data length:len];
    CGImageSourceRef from = CGImageSourceCreateWithData((__bridge CFDataRef)bytes, NULL);
    if (!from) return ZLO_PIC_REFUSED;
    // Every macOS the app runs on reads both kinds.
    int came = ZLO_PIC_REFUSED;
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
