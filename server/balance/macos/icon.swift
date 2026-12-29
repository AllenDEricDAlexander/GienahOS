import AppKit

let path = CommandLine.arguments[1]
let size: CGFloat = 1024
let canvas = NSImage(size: NSSize(width: size, height: size), flipped: false) { _ in
    let board = NSBezierPath(roundedRect: NSRect(x: 84, y: 84, width: 856, height: 856),
                            xRadius: 196, yRadius: 196)
    NSColor(srgbRed: 0.07, green: 0.10, blue: 0.13, alpha: 1).setFill()
    board.fill()
    NSColor(srgbRed: 0.17, green: 0.24, blue: 0.29, alpha: 1).setStroke()
    board.lineWidth = 5
    board.stroke()

    NSColor(srgbRed: 0.19, green: 0.80, blue: 0.72, alpha: 1).setStroke()
    let guide = NSBezierPath()
    guide.move(to: NSPoint(x: 512, y: 253))
    guide.line(to: NSPoint(x: 512, y: 792))
    guide.setLineDash([14, 26], count: 2, phase: 0)
    guide.lineWidth = 6
    guide.stroke()

    let axle = NSBezierPath()
    axle.move(to: NSPoint(x: 253, y: 349))
    axle.line(to: NSPoint(x: 771, y: 349))
    axle.lineCapStyle = .round
    axle.lineWidth = 38
    NSColor(srgbRed: 0.52, green: 0.62, blue: 0.68, alpha: 1).setStroke()
    axle.stroke()

    for x in [249.0, 651.0] {
        let tire = NSBezierPath(roundedRect: NSRect(x: x, y: 244, width: 124, height: 210),
                                xRadius: 43, yRadius: 43)
        NSColor(srgbRed: 0.83, green: 0.89, blue: 0.91, alpha: 1).setFill()
        tire.fill()
        NSColor(srgbRed: 0.16, green: 0.22, blue: 0.27, alpha: 1).setStroke()
        for y in [310.0, 373.0] {
            let tread = NSBezierPath()
            tread.move(to: NSPoint(x: x + 13, y: y))
            tread.line(to: NSPoint(x: x + 111, y: y))
            tread.lineWidth = 13
            tread.stroke()
        }
    }

    NSGraphicsContext.saveGraphicsState()
    let transform = AffineTransform(translationByX: 512, byY: 349)
    (transform as NSAffineTransform).concat()
    (AffineTransform(rotationByDegrees: -12) as NSAffineTransform).concat()
    let chassis = NSBezierPath(roundedRect: NSRect(x: -95, y: 0, width: 190, height: 414),
                              xRadius: 46, yRadius: 46)
    NSColor(srgbRed: 0.19, green: 0.80, blue: 0.72, alpha: 1).setFill()
    chassis.fill()
    NSColor(srgbRed: 0.07, green: 0.10, blue: 0.13, alpha: 1).setFill()
    NSBezierPath(roundedRect: NSRect(x: -37, y: 294, width: 74, height: 74),
                 xRadius: 13, yRadius: 13).fill()
    NSGraphicsContext.restoreGraphicsState()
    return true
}
guard let tiff = canvas.tiffRepresentation,
      let bitmap = NSBitmapImageRep(data: tiff),
      let png = bitmap.representation(using: .png, properties: [:]) else { exit(1) }
try png.write(to: URL(fileURLWithPath: path))
