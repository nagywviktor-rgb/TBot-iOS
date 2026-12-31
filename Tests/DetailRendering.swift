import SwiftUI

// An opaque image should give identical pixels over either backing color,
// even at the fractional edges of a moving mask. Compare the whole frame.
@MainActor func checkDetailRendering() {
    let origin = PosterOrigin()
    let paint = Color(.sRGB,white:0.3,opacity:1)
    let poster = ImageRenderer(content: paint.frame(width:64,height:96)).cgImage!
    origin.image = Image(decorative:poster,scale:1)
    let destination = CGRect(x:0,y:0,width:187,height:388)
    let source = CGRect(x:14.5,y:56.25,width:64,height:96)

    @MainActor func pixels(_ scheme:ColorScheme, _ progress:CGFloat, _ dismissal:CGFloat, _ reduced:Bool) -> [UInt8] {
        let card = paint.frame(width:destination.width,height:destination.height)
            .background(scheme == .light ? Color.white : Color.black)
            .modifier(PosterZoom(origin:origin,source:source,destination:destination,
                                 reduceMotion:reduced,progress:progress,dismissal:dismissal))
            .background(paint)
            .environment(\.colorScheme,scheme)
        let renderer = ImageRenderer(content:card)
        renderer.scale = 3
        let image = renderer.cgImage!
        let context = CGContext(data:nil,width:image.width,height:image.height,bitsPerComponent:8,
                                bytesPerRow:image.width * 4,space:CGColorSpaceCreateDeviceRGB(),
                                bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue)!
        context.draw(image,in:CGRect(x:0,y:0,width:image.width,height:image.height))
        return withExtendedLifetime(context) {
            Array(UnsafeBufferPointer(start:context.data!.assumingMemoryBound(to:UInt8.self),
                                      count:context.bytesPerRow * image.height))
        }
    }

    let frames: [(CGFloat,CGFloat,Bool)] = [
        (0,0,false),(0.23,0,false),(0.55,0,false),(0.9,0,false),(1,0,false),
        (1,0.25,false),(1,0.55,false),(1,0.9,false),(0.45,0.3,false),(1,0,true)
    ]
    for (progress,dismissal,reduced) in frames {
        let light = pixels(.light,progress,dismissal,reduced)
        let dark = pixels(.dark,progress,dismissal,reduced)
        precondition(light.count == dark.count && !light.isEmpty)
        for i in light.indices {
            precondition(abs(Int(light[i]) - Int(dark[i])) <= 3, "Backing leaked at \(progress)/\(dismissal), byte \(i)")
        }
    }
    print("Detail swipe rules and light/dark card edge checks passed.")
}
