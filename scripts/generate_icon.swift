#!/usr/bin/env swift
import AppKit
import CoreGraphics
import Foundation

guard CommandLine.arguments.count >= 2 else {
    fputs("Usage: generate_icon.swift <output.iconset>\n", stderr)
    exit(1)
}

let iconsetPath = CommandLine.arguments[1]
try? FileManager.default.createDirectory(atPath: iconsetPath, withIntermediateDirectories: true)

let specs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

for (filename, px) in specs {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: px,
        pixelsHigh: px,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    )!

    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let ctx = NSGraphicsContext.current!.cgContext
    let s = CGFloat(px)
    let pad = s * 0.08
    let rect = CGRect(x: pad, y: pad, width: s - pad * 2, height: s - pad * 2)
    let radius = rect.width * 0.225

    // Apple HIG Squircle Gradient Background
    let bgPath = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)
    bgPath.addClip()

    let cs = CGColorSpaceCreateDeviceRGB()
    let gradColors = [
        CGColor(red: 0.08, green: 0.16, blue: 0.34, alpha: 1.0),
        CGColor(red: 0.10, green: 0.44, blue: 0.86, alpha: 1.0),
        CGColor(red: 0.12, green: 0.74, blue: 0.64, alpha: 1.0),
    ] as CFArray
    let grad = CGGradient(colorsSpace: cs, colors: gradColors, locations: [0.0, 0.55, 1.0])!
    ctx.drawLinearGradient(
        grad,
        start: CGPoint(x: rect.minX, y: rect.minY),
        end: CGPoint(x: rect.maxX, y: rect.maxY),
        options: []
    )

    // Draw stylized Squarified Treemap Grid Motif inside the icon
    let inner = rect.insetBy(dx: rect.width * 0.18, dy: rect.height * 0.18)
    let gap = max(1.5, s * 0.022)
    let leftW = inner.width * 0.56 - gap * 0.5
    let rightW = inner.width * 0.44 - gap * 0.5

    let blocks: [(CGRect, CGFloat)] = [
        (CGRect(x: inner.minX, y: inner.minY + inner.height * 0.38, width: leftW, height: inner.height * 0.62), 0.94),
        (CGRect(x: inner.minX, y: inner.minY, width: leftW, height: inner.height * 0.38 - gap), 0.68),
        (CGRect(x: inner.minX + leftW + gap, y: inner.minY + inner.height * 0.52, width: rightW, height: inner.height * 0.48), 0.80),
        (CGRect(x: inner.minX + leftW + gap, y: inner.minY, width: rightW, height: inner.height * 0.52 - gap), 0.52),
    ]

    for (bRect, alpha) in blocks {
        let cr = max(1.5, bRect.width * 0.16)
        let bp = NSBezierPath(roundedRect: bRect, xRadius: cr, yRadius: cr)
        NSColor(calibratedWhite: 1.0, alpha: alpha).setFill()
        bp.fill()
    }

    NSGraphicsContext.restoreGraphicsState()

    if let pngData = rep.representation(using: .png, properties: [:]) {
        let outURL = URL(fileURLWithPath: iconsetPath).appendingPathComponent(filename)
        try pngData.write(to: outURL)
    }
}
