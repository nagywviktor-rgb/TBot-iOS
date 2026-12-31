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
    checkPosterHandoff()
    print("Detail swipe, card edges, crossfade and header checks passed.")
}

// A dark thumbnail starts partly behind the header. Sample above and below
// the glass edge as it returns, then check the same frame with the header hidden.
@MainActor private func checkPosterHandoff() {
    let origin = PosterOrigin()
    let source = CGRect(x:12,y:30,width:60,height:90)
    let destination = CGRect(x:0,y:0,width:120,height:240)
    let poster = ImageRenderer(content:Color.black.frame(width:60,height:90)).cgImage!
    origin.image = Image(decorative:poster,scale:1)

    @MainActor func frame(_ progress:CGFloat, _ dismissal:CGFloat, glass:CGFloat?, bar:CGFloat? = nil,
                          from rect:CGRect? = nil) -> CGImage {
        let card = Color.white.frame(width:120,height:240)
            .modifier(PosterZoom(origin:origin,source:rect ?? source,destination:destination,
                                 reduceMotion:false,progress:progress,dismissal:dismissal,
                                 glassBottom:glass,glassTop:bar))
            .background(Color.white)
        return ImageRenderer(content:card).cgImage!
    }
    func brightness(_ image:CGImage, _ y:CGFloat) -> Int {
        let pixel = image.cropping(to:CGRect(x:42,y:y,width:1,height:1))!
        let context = CGContext(data:nil,width:1,height:1,bitsPerComponent:8,bytesPerRow:1,
                                space:CGColorSpaceCreateDeviceGray(),bitmapInfo:CGImageAlphaInfo.none.rawValue)!
        context.draw(pixel,in:CGRect(x:0,y:0,width:1,height:1))
        return Int(context.data!.load(as:UInt8.self))
    }

    for (progress,dismissal) in [(CGFloat(0),CGFloat(0)),(1,1)] {
        let covered = frame(progress,dismissal,glass:60)
        precondition(brightness(covered,50) > 245 && brightness(covered,70) < 10)
        precondition(brightness(frame(progress,dismissal,glass:nil),50) < 10)
    }
    let low = CGRect(x:12,y:140,width:60,height:90)
    for (progress,dismissal) in [(CGFloat(0),CGFloat(0)),(1,1)] {
        let covered = frame(progress,dismissal,glass:nil,bar:200,from:low)
        precondition(brightness(covered,190) < 10 && brightness(covered,210) > 245)
        precondition(brightness(frame(progress,dismissal,glass:nil,bar:nil,from:low),210) < 10)
    }
    let blackout = frame(0.30,0,glass:nil)
    precondition(brightness(blackout,50) < 10 && brightness(blackout,160) < 10, "Opening should reach the solid canvas before revealing the page")
    let reveal = frame(0.70,0,glass:nil)
    let revealTop = brightness(reveal,50)
    let revealBottom = brightness(reveal,160)
    precondition((20...235).contains(revealTop) && abs(revealTop - revealBottom) <= 3, "Opening should fade the full page in from the canvas")
    let half = frame(1,0.5,glass:nil)
    let top = brightness(half,50)
    let bottom = brightness(half,160)
    precondition((20...235).contains(top) && abs(top - bottom) <= 3, "The full page must fade together")
    precondition(brightness(frame(1,0,glass:60),50) > 245)
    precondition(brightness(frame(1,0,glass:nil,bar:200,from:low),210) > 245)

    // Verify search list-row transition expands through the solid canvas and fades cleanly on close.
    let listOrigin = PosterOrigin()
    listOrigin.fromList = true
    let row = CGRect(x:8,y:90,width:104,height:44)
    @MainActor func listFrame(_ progress:CGFloat, _ dismissal:CGFloat) -> CGImage {
        let card = Color.white.frame(width:120,height:240)
            .modifier(PosterZoom(origin:listOrigin,source:row,destination:destination,
                                 reduceMotion:false,progress:progress,dismissal:dismissal))
            .background(Color.black)
        return ImageRenderer(content:card).cgImage!
    }
    precondition(brightness(listFrame(0.30,0),120) < 10, "List row open should reach solid canvas before reveal")
    precondition((20...235).contains(brightness(listFrame(0.70,0),120)), "List row open should fade page in smoothly")
    precondition(brightness(listFrame(1,0),120) > 245, "List row open should settle fully opaque")
    precondition((20...235).contains(brightness(listFrame(1,0.5),120)), "List row close should fade card smoothly")
    precondition(brightness(listFrame(1,1),120) < 10, "List row close should dissolve completely")
}
