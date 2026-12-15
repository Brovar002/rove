#!/usr/bin/env swift
// Run with swift scripts/make-icon.swift on macOS. Core Graphics draws the
// artwork at each resolution. The app build uses the checked-in ICNS file.
import CoreGraphics
import Foundation
import ImageIO

let space = CGColorSpace(name: CGColorSpace.sRGB)!

func color(_ hex: Int, _ alpha: CGFloat = 1) -> CGColor {
    let rgb = [16, 8, 0].map { CGFloat((hex >> $0) & 255) / 255 }
    return CGColor(colorSpace: space, components: rgb + [alpha])!
}

func point(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }

// Draw a continuous corner four times around the center of the 1024 px grid.
func tile(_ radius: CGFloat) -> CGPath {
    let path = CGMutablePath()
    path.move(to: point(512, 512 - radius))
    for turn in 0..<4 {
        let transform = CGAffineTransform(translationX: 512, y: 512)
            .rotated(by: CGFloat(turn) * .pi / 2)
            .scaledBy(x: radius, y: radius)
        path.addLine(to: point(0.35, -1), transform: transform)
        path.addCurve(to: point(0.875, -0.875), control1: point(0.632, -1),
                      control2: point(0.755, -0.995), transform: transform)
        path.addCurve(to: point(1, -0.35), control1: point(0.995, -0.755),
                      control2: point(1, -0.632), transform: transform)
        path.addLine(to: point(1, 0), transform: transform)
    }
    path.closeSubpath()
    return path
}

func polygon(_ points: [CGPoint], corner: CGFloat = 0) -> CGPath {
    let path = CGMutablePath()
    if corner == 0 {
        path.addLines(between: points)
    } else {
        let a = points.first!, b = points.last!
        path.move(to: point((a.x + b.x) / 2, (a.y + b.y) / 2))
        for (i, p) in points.enumerated() {
            path.addArc(tangent1End: p, tangent2End: points[(i + 1) % points.count], radius: corner)
        }
    }
    path.closeSubpath()
    return path
}

func artwork(_ pixels: Int) -> CGImage {
    let ctx = CGContext(data: nil, width: pixels, height: pixels, bitsPerComponent: 8,
                        bytesPerRow: 0, space: space,
                        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    let scale = CGFloat(pixels) / 1024
    ctx.translateBy(x: 0, y: CGFloat(pixels))
    ctx.scaleBy(x: scale, y: -scale)

    func gradient(_ path: CGPath, _ from: CGPoint, _ to: CGPoint, _ stops: [CGColor]) {
        ctx.saveGState()
        ctx.addPath(path)
        ctx.clip()
        let ramp = CGGradient(colorsSpace: space, colors: stops as CFArray, locations: nil)!
        ctx.drawLinearGradient(ramp, start: from, end: to,
                               options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
        ctx.restoreGState()
    }

    func shadow(_ path: CGPath, _ y: CGFloat, _ blur: CGFloat, _ tint: CGColor) {
        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -y * scale), blur: blur * scale, color: tint)
        ctx.addPath(path)
        ctx.setFillColor(color(0x040a10))
        ctx.fillPath()
        ctx.restoreGState()
    }

    let small = pixels <= 32
    let radius: CGFloat = small ? 448 : 412
    let outer = tile(radius)
    shadow(outer, 18, 30, color(0x000513, 0.32))
    shadow(outer, 5, 6, color(0x000513, 0.28))
    gradient(outer, point(465, 100), point(520, 935),
             [color(0xacc7dd), color(0x293d53), color(0x162535), color(0x07121e), color(0x273b4b)])
    let surface = tile(radius - 5)
    gradient(surface, point(247, 69), point(642, 846),
             [color(0x2d4d69), color(0x1b2b40), color(0x0e1c2a), color(0x070d17)])

    // The paths use the same split chevron and notch as mark() in src/icons.rs.
    let unit: CGFloat = small ? 31 : 28
    func m(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
        point(512 + (x - 11.25) * unit, 482 + (y - 11) * unit)
    }
    let peak = m(11.5, 2), join = m(15, 7.5), foot = m(7, 20)
    let top = m(15.8, 9.25), notch = m(15.5, 19)
    let left = polygon([m(0, 20), peak, join, foot], corner: 9)
    let right = polygon([m(10.5, 17.5), top, m(22.5, 20), m(16, 20), notch,
                         m(14.75, 20), m(9, 20)], corner: 5)
    ctx.addPath(surface)
    ctx.clip()
    for path in [left, right] {
        shadow(path, 8, 115, color(0x168eed, 0.42))
        shadow(path, 21, 21, color(0x000712, 0.84))
        ctx.saveGState()
        ctx.translateBy(x: 0, y: small ? 0 : 7)
        gradient(path, peak, m(3, 20), [color(0x64b4e1), color(0x0c5ba0), color(0x07345f)])
        ctx.restoreGState()
    }
    gradient(left, peak, m(3, 20),
             [color(0xccf8ff), color(0x84e8ff), color(0x50b9ff), color(0x258cea)])
    gradient(right, top, m(16, 20),
             [color(0x96edff), color(0x36baff), color(0x1289da)])

    // Fold each face along a ridge. Clip the facets inside the milled edges.
    func facet(_ face: CGPath, _ ridge: [CGPoint], _ start: CGPoint, _ end: CGPoint,
               _ palette: [CGColor]) {
        ctx.saveGState()
        ctx.addPath(face)
        ctx.clip()
        gradient(polygon(ridge), start, end, palette)
        if !small {
            ctx.addPath(face)
            ctx.setLineWidth(4)
            ctx.setStrokeColor(color(0xd8fbff, 0.5))
            ctx.strokePath()
        }
        ctx.restoreGState()
    }
    facet(left, [peak, m(3.75, 20), m(-3, 23), m(-3, 2)], peak, m(0, 20),
          [color(0xf4feff), color(0x7bdfff), color(0x57bdfa)])
    facet(right, [top, notch, m(15.5, 22), m(25, 22), m(25, 8)], top, m(21, 20),
          [color(0x439cfc), color(0x2278e1), color(0x1152bd)])
    if !small {
        // A narrow reflection continues across both polished faces.
        for face in [left, right] {
            gradient(face, m(5, 6), m(10, 15),
                     [color(0xffffff, 0), color(0xffffff, 0.12), color(0xffffff, 0)])
            gradient(face, m(8, 18.5), m(8, 20),
                     [color(0x97eaff, 0), color(0x97eaff, 0.07)])
        }
    }
    // Soft light from the upper-left edge.
    let diffuse = [color(0xa6ecff, 0.16), color(0xa6ecff, 0)]
    ctx.drawRadialGradient(CGGradient(colorsSpace: space, colors: diffuse as CFArray, locations: nil)!,
                           startCenter: point(296, 50), startRadius: 0,
                           endCenter: point(296, 50), endRadius: 390, options: [])
    return ctx.makeImage()!
}

func png(_ pixels: Int, to url: URL) throws {
    guard let output = CGImageDestinationCreateWithURL(url as CFURL, "public.png" as CFString, 1, nil)
    else { throw CocoaError(.fileWriteUnknown) }
    CGImageDestinationAddImage(output, artwork(pixels), nil)
    guard CGImageDestinationFinalize(output) else { throw CocoaError(.fileWriteUnknown) }
}

func buildIcon() throws {
    let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
    let files = FileManager.default
    let scratch = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    let set = scratch.appendingPathComponent("Rove.iconset")
    try files.createDirectory(at: set, withIntermediateDirectories: true)
    defer { try? files.removeItem(at: scratch) }

    for size in [16, 32, 128, 256, 512] {
        for multiplier in [1, 2] {
            let suffix = multiplier == 2 ? "@2x" : ""
            let name = "icon_\(size)x\(size)\(suffix).png"
            try png(size * multiplier, to: set.appendingPathComponent(name))
        }
    }

    let icns = scratch.appendingPathComponent("Rove.icns")
    let tool = Process()
    tool.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
    tool.arguments = ["-c", "icns", "-o", icns.path, set.path]
    try tool.run()
    tool.waitUntilExit()
    guard tool.terminationStatus == 0 else { throw CocoaError(.fileWriteUnknown) }

    let images = root.appendingPathComponent("docs/images")
    try files.createDirectory(at: images, withIntermediateDirectories: true)
    try Data(contentsOf: icns).write(to: root.appendingPathComponent("macos/Rove.icns"), options: .atomic)
    let preview = try Data(contentsOf: set.appendingPathComponent("icon_512x512.png"))
    try preview.write(to: images.appendingPathComponent("icon.png"), options: .atomic)
}

do {
    try buildIcon()
} catch {
    FileHandle.standardError.write(Data("Icon generation failed. \(error)\n".utf8))
    exit(1)
}
