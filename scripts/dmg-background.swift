// Generate both resolutions of the Finder background. The app and Applications
// icons are live Finder items, never part of the background.
import CoreGraphics
import CoreText
import Foundation
import ImageIO

let space = CGColorSpace(name: CGColorSpace.sRGB)!
let args = CommandLine.arguments
guard args.count == 4 else {
    fatalError("Usage: swift dmg-background.swift <output directory> <version> <architecture>")
}
let output = URL(fileURLWithPath: args[1], isDirectory: true)
let width = 680, height = 420

func color(_ hex: Int, _ alpha: CGFloat = 1) -> CGColor {
    let rgb = [16, 8, 0].map { CGFloat((hex >> $0) & 255) / 255 }
    return CGColor(colorSpace: space, components: rgb + [alpha])!
}

func p(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }

func draw(_ scale: Int) throws {
    let ctx = CGContext(data: nil, width: width * scale, height: height * scale,
                        bitsPerComponent: 8, bytesPerRow: 0, space: space,
                        bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
    ctx.translateBy(x: 0, y: CGFloat(height * scale))
    ctx.scaleBy(x: CGFloat(scale), y: -CGFloat(scale))
    ctx.setLineJoin(.round)
    ctx.setLineCap(.round)

    func ramp(_ stops: [CGColor]) -> CGGradient {
        CGGradient(colorsSpace: space, colors: stops as CFArray, locations: nil)!
    }
    func glow(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ hex: Int, _ opacity: CGFloat) {
        ctx.saveGState()
        ctx.translateBy(x: x, y: y)
        ctx.scaleBy(x: w, y: h)
        ctx.drawRadialGradient(ramp([color(hex, opacity), color(hex, opacity * 0.41), color(hex, 0)]),
                               startCenter: .zero, startRadius: 0, endCenter: .zero,
                               endRadius: 1, options: [])
        ctx.restoreGState()
    }
    func line(_ points: [CGPoint], _ stroke: CGColor, _ weight: CGFloat = 1) {
        ctx.setLineWidth(weight)
        ctx.setStrokeColor(stroke)
        ctx.addLines(between: points)
        ctx.strokePath()
    }
    func fill(_ points: [CGPoint], _ tint: CGColor) {
        ctx.setFillColor(tint)
        ctx.addLines(between: points)
        ctx.closePath()
        ctx.fillPath()
    }
    func text(_ string: String, _ font: String, _ size: CGFloat, _ tint: CGColor,
              _ x: CGFloat, _ baseline: CGFloat, align: CGFloat = 0, kern: CGFloat = 0) {
        let attr = NSAttributedString(string: string, attributes: [
            NSAttributedString.Key(kCTFontAttributeName as String): CTFontCreateWithName(font as CFString, size, nil),
            NSAttributedString.Key(kCTForegroundColorAttributeName as String): tint,
            NSAttributedString.Key(kCTKernAttributeName as String): kern
        ])
        let label = CTLineCreateWithAttributedString(attr)
        let advance = CGFloat(CTLineGetTypographicBounds(label, nil, nil, nil))
        ctx.saveGState()
        ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        ctx.textPosition = p(x - advance * align, baseline)
        CTLineDraw(label, ctx)
        ctx.restoreGState()
    }

    // Fixed seed keeps the two representations registered pixel for pixel.
    var seed: UInt64 = 126
    func random() -> CGFloat {
        seed = seed &* 6364136223846793005 &+ 1442695040888963407
        return CGFloat(seed >> 40) / 16777216
    }
    ctx.drawLinearGradient(ramp([color(0x080f1c), color(0x101f34), color(0x13314e), color(0x367aa0)]),
                           start: p(340, 5), end: p(340, 420), options: [.drawsBeforeStartLocation])
    glow(45, 50, 365, 240, 0x156294, 0.28)
    glow(601, 192, 324, 302, 0x114d7e, 0.42)
    glow(353, 405, 380, 125, 0x46d1f6, 0.63)
    for _ in 0..<185 {
        let x = random() * 680, y = 55 + random() * 313
        let r = 0.22 + pow(random(), 3) * 0.57
        ctx.setFillColor(color(0xc0eaff, 0.12 + random() * 0.5))
        ctx.fillEllipse(in: CGRect(x: x - r, y: y - r, width: r*2, height: r*2))
    }
    for (x,y) in [(55,139), (256,83), (597,268), (403,238), (111,255), (463,101)] {
        let a = CGFloat(x), b = CGFloat(y)
        glow(a,b,8,8,0x68ceff,0.22)
        fill([p(a,b-3.1),p(a+0.6,b-0.6),p(a+2.6,b),p(a+0.6,b+0.6),
              p(a,b+3.1),p(a-0.6,b+0.6),p(a-2.6,b),p(a-0.6,b-0.6)],color(0xe0f6ff,0.86))
    }

    // Layer ridges back to front, with lit, faceted north faces.
    func ridge(_ vertices: [CGPoint], _ base: Int, _ light: Int, _ ice: Int) {
        var edge = [vertices[0]]
        for (a,b) in zip(vertices,vertices.dropFirst()) {
            let count = max(1, Int((b.x - a.x) / 2.4))
            for j in 1...count {
                let t = CGFloat(j) / CGFloat(count)
                edge.append(p(a.x + (b.x-a.x)*t, a.y + (b.y-a.y)*t + (random()-0.5)*3.2))
            }
        }
        let path = CGMutablePath()
        path.addLines(between: edge + [p(680,425),p(0,425)])
        path.closeSubpath()
        ctx.saveGState()
        ctx.addPath(path)
        ctx.clip()
        let highest = vertices.map(\.y).min()!
        ctx.drawLinearGradient(ramp([color(light),color(base)]),start:p(340,highest),
                               end:p(340,418),options:[.drawsBeforeStartLocation,.drawsAfterEndLocation])
        for (a,b) in zip(vertices,vertices.dropFirst()) {
            let facing = (a.x < 340) == (a.y < b.y)
            let shade = facing ? ice : base
            let foot = p((a.x+b.x)*0.5 + (random()-0.5)*76, max(a.y,b.y) + 35 + random()*58)
            fill([a,b,foot],color(shade, facing ? 0.36 : 0.68))
            for j in 0..<9 {
                let t = CGFloat(j)/9
                let pos = p(a.x + (b.x-a.x)*t, a.y + (b.y-a.y)*t)
                let end = p(pos.x + (b.x-a.x)/8,pos.y+(b.y-a.y)/8)
                let len = pow(random(),2)*0.57
                let tip = p(pos.x+(foot.x-pos.x)*len,pos.y+(foot.y-pos.y)*len)
                fill([pos, end, tip], color(shade, 0.13+random()*0.61))
            }
        }
        ctx.restoreGState()
        line(edge,color(ice,0.32),0.65)
    }
    ridge([p(0,306),p(54,273),p(79,288),p(114,271),p(158,309),p(173,303),
           p(203,327),p(249,314),p(268,332),p(292,323),p(336,351),p(368,333),
           p(399,345),p(447,310),p(473,315),p(527,276),p(555,292),p(597,262),
           p(629,286),p(680,245)],0x1c486c,0x31618a,0x91dcff)
    ridge([p(0,284),p(29,270),p(48,279),p(74,244),p(101,281),p(117,287),
           p(154,322),p(163,319),p(202,336),p(228,356),p(255,349),p(318,378),
           p(382,358),p(428,362),p(486,330),p(509,335),p(552,295),p(572,291),
           p(623,233),p(647,259),p(680,283)],0x0b2541,0x193e65,0x70bfe8)
    ridge([p(0,305),p(35,292),p(63,321),p(75,316),p(109,344),p(148,334),
           p(172,357),p(203,354),p(268,391),p(340,410),p(411,390),p(485,352),
           p(512,364),p(578,323),p(600,331),p(654,273),p(680,304)],0x091b32,0x12304e,0x316692)
    ridge([p(0,315),p(60,351),p(90,353),p(157,386),p(197,383),p(277,408),
           p(330,426),p(394,408),p(465,400),p(543,368),p(590,352),p(617,356),
           p(680,322)],0x060f1e,0x0a1c30,0x1c3954)

    // The small split mark uses the same proportions as the in-app wordmark.
    func mark(_ x: CGFloat, _ y: CGFloat) -> CGPoint { p(30 + x*1.25, 22 + y*1.25) }
    fill([mark(0,20),mark(11.5,2),mark(15,7.5),mark(7,20)],color(0x8cddff))
    fill([mark(9,20),mark(15.8,9.25),mark(22.5,20),mark(16,20),mark(15.5,19),mark(14.75,20)],color(0x30a9fa))
    text("rove","Menlo-Bold",22,color(0xe6f4ff),67,44,kern:-0.9)
    let chip = args[3] == "arm64" ? "Apple Silicon" : "Intel"
    text("\(chip)   /   v\(args[2])","Menlo",11,color(0xacc9df),650,40,align:1)
    line([p(30,65),p(650,65)],color(0xa6ceef,0.18),0.75)

    for x: CGFloat in [175,505] {
        glow(x,162,100,103,0x289eee,0.18)
        // Finder uses dark labels on image backgrounds, even in dark mode.
        // Keep the text live and give it a light surface independent of locale.
        let label = CGRect(x: x - 65, y: 220, width: 130, height: 25)
        ctx.saveGState()
        ctx.addPath(CGPath(roundedRect: label, cornerWidth: 5, cornerHeight: 5, transform: nil))
        ctx.clip()
        ctx.drawLinearGradient(ramp([color(0xc0e7fd), color(0x93c8e9)]),
                               start: p(x, 220), end: p(x, 245), options: [])
        ctx.restoreGState()
        for sx: CGFloat in [-1,1] {
            for sy: CGFloat in [-1,1] {
                let a = x + sx*70, b = 158 + sy*56
                line([p(a-sx*12,b),p(a,b),p(a,b-sy*12)],color(0x80cefc,0.40),1.2)
            }
        }
    }
    // A dotted path with a brighter leading edge connects the two drop targets.
    for i in 0..<11 {
        let x = CGFloat(i)*6.5+268
        ctx.setFillColor(color(0x7ed2ff,0.18+CGFloat(i)*0.065))
        ctx.fillEllipse(in:CGRect(x:x,y:159.5,width:3,height:3))
    }
    line([p(341,161),p(404,161)],color(0x86ddff),2.6)
    line([p(391,148),p(404,161),p(391,174)],color(0x86ddff),2.6)
    text("Drag Rove to Applications", "HelveticaNeue-Medium", 21, color(0xf0f8ff),
         340, 294, align: 0.5, kern: 0.1)

    let name = scale == 1 ? "install.png" : "install@2x.png"
    let path = output.appendingPathComponent(name)
    guard let file = CGImageDestinationCreateWithURL(path as CFURL,"public.png" as CFString,1,nil),
          let image = ctx.makeImage() else { throw CocoaError(.fileWriteUnknown) }
    CGImageDestinationAddImage(file,image,[kCGImagePropertyDPIWidth:72*scale,
                                           kCGImagePropertyDPIHeight:72*scale] as CFDictionary)
    guard CGImageDestinationFinalize(file) else { throw CocoaError(.fileWriteUnknown) }
}

try draw(1)
try draw(2)
