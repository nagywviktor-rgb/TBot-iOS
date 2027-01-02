import SwiftUI

// An opaque image should give identical pixels over either backing color,
// even at the fractional edges of a moving mask. Compare the whole frame.
@MainActor func checkDetailRendering() {
    checkDisclosureRendering()
    checkFullScreenBackdrop()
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

private func checkFullScreenBackdrop() {
    let layout = DetailBackdropLayout(width:440,safeTop:62)
    precondition(layout.top == 51 && layout.titleY == 333.5)
    precondition(layout.height == 397.5 && layout.fade == 84)
    let bar = ActionBarLayout(screenWidth:440)
    let y = 956 - ActionBarLayout.bottom - (ActionBarLayout.height + ActionBarLayout.control) / 2
    precondition(bar.margin == 28 && bar.fieldWidth() == 324 && y == 879)
    precondition(bar.margin + bar.fieldWidth() + ActionBarLayout.gap == 364)
    precondition(ActionBarLayout.control == 48)
    for width: CGFloat in [320,375,390,402,430,440] {
        let row = ActionBarLayout(screenWidth:width)
        let used = row.fieldWidth() + ActionBarLayout.gap + ActionBarLayout.control + 2 * row.margin
        precondition(abs(used - width) < 0.001)
    }

    // Render a wider-than-visible photo to exercise the centered crop.
    // The first 12 source rows are the six points directly below the Island.
    let space = CGColorSpace(name:CGColorSpace.sRGB)!
    let format = CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
    func bitmap(_ width:Int, _ height:Int) -> CGContext {
        CGContext(data:nil,width:width,height:height,bitsPerComponent:8,bytesPerRow:width*4,
                  space:space,bitmapInfo:format)!
    }
    func render(split:Bool,lower:CGFloat) -> [UInt8] {
        let input = bitmap(1200,693)
        input.setFillColor(red:0,green:lower,blue:0,alpha:1)
        input.fill(CGRect(x:0,y:0,width:1200,height:693))
        input.setFillColor(red:1,green:1,blue:1,alpha:1)
        input.fill(CGRect(x:0,y:681,width:1200,height:12))
        if split {
            input.setFillColor(red:0,green:0,blue:1,alpha:1)
            input.fill(CGRect(x:160,y:681,width:440,height:12))
            input.setFillColor(red:1,green:0,blue:0,alpha:1)
            input.fill(CGRect(x:600,y:681,width:440,height:12))
        }
        let image = DetailBackdrop.render(input.makeImage()!,layout:layout)!
        precondition(image.width == 880 && image.height == 795)
        let output = bitmap(880,795)
        output.draw(image,in:CGRect(x:0,y:0,width:880,height:795))
        return withExtendedLifetime(output) {
            Array(UnsafeBufferPointer(start:output.data!.assumingMemoryBound(to:UInt8.self),
                                      count:output.bytesPerRow * output.height))
        }
    }
    let white = render(split:false,lower:0)
    let end = 102 * 880 * 4
    precondition(white.prefix(end).allSatisfy { $0 == 255 }, "Black below must not gray the white extension")
    let split = render(split:true,lower:0)
    let changed = render(split:true,lower:1)
    precondition(split.prefix(end) == changed.prefix(end), "Only the top six points should affect the blend")
    for y in 0..<102 {
        let left = (y*880+120)*4, right = (y*880+760)*4
        precondition(split[left] == 0 && split[left+2] == 255)
        precondition(split[right] == 255 && split[right+2] == 0)
    }
    precondition(split[(end-3520)..<end].elementsEqual(split[end..<(end+3520)]))
    precondition(split[end+12*3520+1] == 0 && changed[end+12*3520+1] == 255)
}

// Compare the whole mask to a top-aligned reference at intermediate frames.
// Even one row of pixels below the reveal would be drawn over the next item.
@MainActor private func checkDisclosureRendering() {
    func alpha(_ image:CGImage) -> [UInt8] {
        let context = CGContext(data:nil,width:image.width,height:image.height,bitsPerComponent:8,
                                bytesPerRow:image.width * 4,space:CGColorSpaceCreateDeviceRGB(),
                                bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue)!
        context.draw(image,in:CGRect(x:0,y:0,width:image.width,height:image.height))
        return withExtendedLifetime(context) {
            let bytes = context.data!.assumingMemoryBound(to:UInt8.self)
            return stride(from:3,to:context.bytesPerRow * image.height,by:4).map { bytes[$0] }
        }
    }
    for height:CGFloat in [56,144,480] {
        for fraction:CGFloat in [0,0.125,0.5,0.875,1,0.75,0.25,0] {
            let row = Color.white.frame(width:64,height:height)
                .clipShape(DisclosureMask(progress:fraction))
            let reference = Color.white.frame(width:64,height:height * fraction)
                .frame(width:64,height:height,alignment:.top)
            let actual = alpha(ImageRenderer(content:row).cgImage!)
            let expected = alpha(ImageRenderer(content:reference).cgImage!)
            precondition(actual == expected && expected.filter { $0 > 0 }.count == Int(64 * height * fraction))
        }
    }
    print("Disclosure clipping checks passed.")
}

// A dark thumbnail starts partly behind the header. Check the entire glass
// falloff at both ends of the zoom, then compare with the header hidden.
@MainActor private func checkPosterHandoff() {
    let origin = PosterOrigin()
    let source = CGRect(x:12,y:30,width:60,height:90)
    let destination = CGRect(x:0,y:0,width:120,height:240)
    let poster = ImageRenderer(content:Color.black.frame(width:60,height:90)).cgImage!
    origin.image = Image(decorative:poster,scale:1)

    let header = CGRect(x:0,y:0,width:120,height:100)
    @MainActor func frame(_ progress:CGFloat, _ dismissal:CGFloat, glass:CGRect?, bar:CGFloat? = nil,
                          from rect:CGRect? = nil) -> CGImage {
        let card = Color.white.frame(width:120,height:240)
            .modifier(PosterZoom(origin:origin,source:rect ?? source,destination:destination,
                                 reduceMotion:false,progress:progress,dismissal:dismissal,
                                 headerGlass:glass,glassTop:bar))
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

    // Compare the actual masks at every scan line. The same curve must
    // run in opposite directions for the Details artwork and top bars.
    @MainActor func tint(_ header:Bool) -> CGImage {
        let mask = Color.white.mask(DetailGlass.tintMask(header:header))
            .background(Color.black).frame(width:60,height:100)
        return ImageRenderer(content:mask).cgImage!
    }
    let topMask = tint(true)
    let detailMask = tint(false)
    for y in 0..<100 {
        let difference = brightness(topMask,CGFloat(y)) - brightness(detailMask,CGFloat(99-y))
        precondition(abs(difference) <= 3, "Header and Details fades must match")
    }

    for (progress,dismissal) in [(CGFloat(0),CGFloat(0)),(1,1)] {
        let covered = frame(progress,dismissal,glass:header)
        let levels = [42,60,76,91,105].map { brightness(covered,CGFloat($0)) }
        // The header now starts fading immediately, even above the midpoint.
        precondition(levels[0] > 100 && levels[0] < 245 && levels[4] < 10)
        precondition(levels[0] > levels[1] && levels[1] > levels[2] &&
                     levels[2] > levels[3] && levels[3] > levels[4], "Header must fade gradually")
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
    precondition(brightness(frame(1,0,glass:header),50) > 245)
    precondition(brightness(frame(1,0,glass:nil,bar:200,from:low),210) > 245)

    // Verify search list-row transition expands through the solid canvas and fades cleanly on close.
    let listOrigin = PosterOrigin()
    listOrigin.fromList = true
    let row = CGRect(x:8,y:90,width:104,height:44)
    @MainActor func listFrame(_ progress:CGFloat, _ dismissal:CGFloat, page:Color = .white,
                              canvas:Color = .black) -> CGImage {
        let card = page.frame(width:120,height:240)
            .modifier(PosterZoom(origin:listOrigin,source:row,destination:destination,
                                 reduceMotion:false,progress:progress,dismissal:dismissal,canvas:canvas))
            .background(Color.black)
        return ImageRenderer(content:card).cgImage!
    }
    // The recorded flash occurs before the card reaches full opacity. Check
    // both canvas colors, including a reversal while the card is still lifting.
    for step in 0...15 {
        let p = CGFloat(step) / 50
        precondition(brightness(listFrame(p,0),112) < 10, "Page flashed through the dark canvas")
        let light = brightness(listFrame(p,0,page:.black,canvas:.white),112)
        let plain = brightness(listFrame(p,0,canvas:.white),112)
        precondition(abs(light - plain) <= 3, "Page flashed through the light canvas")
    }
    precondition(brightness(listFrame(0.25,0.25),112) < 10, "Reversing early should keep the page hidden")
    var previous = 0
    for step in 6...20 {
        let level = brightness(listFrame(CGFloat(step) / 20,0),120)
        precondition(level >= previous, "List page should fade in only once")
        previous = level
    }
    precondition((20...235).contains(brightness(listFrame(0.70,0),120)), "List row open should fade page in smoothly")
    precondition(brightness(listFrame(1,0),120) > 245, "List row open should settle fully opaque")
    precondition((20...235).contains(brightness(listFrame(1,0.5),120)), "List row close should fade card smoothly")
    precondition(brightness(listFrame(1,1),120) < 10, "List row close should dissolve completely")

    // Soft glass starts clear and ends opaque with a shallow slope on both edges.
    let ramp = (0...24).map { DetailGlass.ease(CGFloat($0) / 24) }
    precondition(ramp.first == 0 && ramp.last == 1 && ramp == ramp.sorted())
    precondition(ramp[1] < 0.01 && ramp[23] > 0.99 && ramp[12] == 0.5)
}
