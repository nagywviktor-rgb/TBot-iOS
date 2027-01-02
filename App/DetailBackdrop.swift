import Foundation
import CoreGraphics

struct DetailBackdropLayout: Hashable {
    let width: CGFloat
    let top: CGFloat
    let overlap: CGFloat

    init(width: CGFloat, safeTop: CGFloat, overlap: CGFloat = 64) {
        self.width = width
        // The resting Island on a 16 Pro Max ends at 14 + 37 pt. Keep
        // this independent of the artwork and of the navigation buttons.
        self.top = min(51,max(0,safeTop))
        self.overlap = overlap
    }

    var titleY: CGFloat { width * 9 / 16 + 86 }
    var height: CGFloat { titleY + overlap }
    var fade: CGFloat { overlap + 20 }
}

// One bitmap per loaded header. Keeping the extension and photo together
// prevents a one-pixel gap during parallax, pull-down or poster zoom.
actor DetailBackdrop {
    static let shared = DetailBackdrop()
    private typealias RGB = SIMD3<Float>

    func prepare(_ image: CGImage, layout: DetailBackdropLayout) -> CGImage? {
        Self.render(image,layout:layout)
    }

    static func render(_ image: CGImage, layout: DetailBackdropLayout) -> CGImage? {
        // Match the sample's two pixels per point, independent of screen scale.
        let w = Int((layout.width * 2).rounded())
        let h = Int((layout.height * 2).rounded())
        let rows = Int((layout.top * 2).rounded())
        let photoHeight = h - rows
        guard !Task.isCancelled, w > 0, photoHeight >= 12,
              let space = CGColorSpace(name:CGColorSpace.sRGB),
              let context = CGContext(data:nil,width:w,height:h,bitsPerComponent:8,
                                      bytesPerRow:w * 4,space:space,
                                      bitmapInfo:CGBitmapInfo.byteOrder32Big.rawValue |
                                        CGImageAlphaInfo.premultipliedLast.rawValue),
              let bytes = context.data?.assumingMemoryBound(to:UInt8.self) else { return nil }

        // Bitmap rows start at the top, while Core Graphics draws from the
        // bottom. Crop horizontally from the center and vertically from the top.
        let scale = max(CGFloat(w) / CGFloat(image.width),CGFloat(photoHeight) / CGFloat(image.height))
        let width = CGFloat(image.width) * scale
        let height = CGFloat(image.height) * scale
        context.interpolationQuality = .high
        context.draw(image,in:CGRect(x:(CGFloat(w) - width) / 2,y:CGFloat(photoHeight) - height,
                                     width:width,height:height))
        guard rows > 0 else { return context.makeImage() }
        func pixel(_ x: Int, _ y: Int) -> RGB {
            let p = ((rows + y) * w + min(w - 1,max(0,x))) * 4
            return RGB(Float(bytes[p]),Float(bytes[p+1]),Float(bytes[p+2]))
        }
        let edge = (0..<w).map { pixel($0,0) }
        let drift = directions(width:w,pixel:pixel)
        var band = [RGB](repeating:.zero,count:w)
        for x in 0..<w {
            // Only the top six points of the actual visible crop contribute.
            for y in 0..<12 {
                let offset = Int((drift[x] * Float(y)).rounded())
                band[x] += pixel(x + offset,y)
            }
            band[x] /= 12
        }

        // Interpolate between bounded triangular filters. The joining row
        // is an exact copy, then the wider samples gradually soften detail.
        let radii = [0,1,2,4,7,11,16,23,32,46,65,88]
        let levels = radii.map { filtered(edge:edge,band:band,radius:$0) }
        var seed: UInt32 = 257021
        func noise() -> Float {
            seed = seed &* 1664525 &+ 1013904223
            return Float(seed) / 4294967296
        }
        var hi = 1
        for j in 0..<rows {
            guard !Task.isCancelled else { return nil }
            let t = Float(j) / Float(max(1,rows - 1))
            let rise = 1 - exp(-3.5 * t)
            let radius = 76 * pow(t,0.88)
            while Float(radii[hi]) < radius { hi += 1 }
            let mix = (radius - Float(radii[hi-1])) / Float(radii[hi] - radii[hi-1])
            let step = 7 * rise + 4 * t
            for x in 0..<w {
                var position = Float(x)
                for _ in 0..<3 {
                    let a = Int(position), b = min(w-1,a+1)
                    let slope = drift[a] + (position - Float(a)) * (drift[b] - drift[a])
                    position = min(Float(w-1),max(0,position - step * slope))
                }
                let a = Int(position), b = min(w-1,a+1)
                let fraction = position - Float(a)
                let low = levels[hi-1][a] + (levels[hi-1][b] - levels[hi-1][a]) * fraction
                let high = levels[hi][a] + (levels[hi][b] - levels[hi][a]) * fraction
                let color = low + (high - low) * mix
                let grain = (noise() + noise() - 1) * 2.3 * rise
                let index = ((rows - j - 1) * w + x) * 4
                for channel in 0..<3 {
                    let c = color[channel]
                    let value = c + grain * min(1,c / 6,(255 - c) / 6)
                    bytes[index + channel] = UInt8(clamping:Int(value.rounded()))
                }
                bytes[index+3] = 255
            }
        }
        return context.makeImage()
    }

    // Follow sloping color boundaries instead of stretching each bright
    // pixel into a vertical line. Limit the slope in noisy or flat regions.
    private static func directions(width: Int, pixel: (Int,Int) -> RGB) -> [Float] {
        var gradients = [SIMD2<Float>](repeating:.zero,count:width)
        for x in 0..<width {
            var cross = RGB.zero, energy = RGB.zero
            for y in stride(from:2,to:10,by:2) {
                let dx = pixel(x+2,y) - pixel(x-2,y)
                let dy = pixel(x,y+2) - pixel(x,y-2)
                cross += dx * dy
                energy += dx * dx + dy * dy * Float(0.25)
            }
            gradients[x] = SIMD2(cross.sum(),energy.sum() + 150)
        }
        return (0..<width).map { x in
            var sum = SIMD2<Float>.zero
            for k in -32...32 {
                sum += gradients[min(width-1,max(0,x+k))] * Float(33 - abs(k))
            }
            return min(0.55,max(-0.55,sum.x / sum.y))
        }
    }

    private static func filtered(edge: [RGB], band: [RGB], radius: Int) -> [RGB] {
        guard radius > 0 else { return edge }
        let mix = min(0.94,Float(radius) / 17)
        let line = edge.indices.map { edge[$0] + (band[$0] - edge[$0]) * mix }
        let weight = Float((radius + 1) * (radius + 1))
        return line.indices.map { x in
            var sum = RGB.zero
            for k in -radius...radius {
                sum += line[min(line.count-1,max(0,x+k))] * Float(radius + 1 - abs(k))
            }
            return sum / weight
        }
    }
}
