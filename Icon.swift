import Foundation
import CoreGraphics
import ImageIO
let rgb = CGColorSpaceCreateDeviceRGB()
for scale in [2,3] {
    let side = scale * 60
    let c = CGContext(data:nil,width:side,height:side,bitsPerComponent:8,bytesPerRow:0,space:rgb,bitmapInfo:CGImageAlphaInfo.noneSkipLast.rawValue)!
    c.scaleBy(x:CGFloat(scale),y:CGFloat(scale))
    let colors = [CGColor(red:0.16,green:0.82,blue:1,alpha:1),CGColor(red:0.08,green:0.32,blue:0.93,alpha:1),CGColor(red:0.11,green:0.04,blue:0.42,alpha:1)] as CFArray
    let gradient = CGGradient(colorsSpace:rgb,colors:colors,locations:nil)!
    c.drawLinearGradient(gradient,start:CGPoint(x:10,y:60),end:CGPoint(x:50,y:0),options:[.drawsBeforeStartLocation,.drawsAfterEndLocation])
    c.setStrokeColor(CGColor(gray:1,alpha:1))
    c.setLineWidth(6)
    c.setLineCap(.round)
    c.move(to:CGPoint(x:14,y:45))
    c.addLine(to:CGPoint(x:46,y:45))
    c.move(to:CGPoint(x:27,y:44))
    c.addLine(to:CGPoint(x:27,y:14))
    c.strokePath()
    c.setFillColor(CGColor(gray:1,alpha:1))
    c.move(to:CGPoint(x:36,y:33))
    c.addLine(to:CGPoint(x:47,y:26))
    c.addLine(to:CGPoint(x:36,y:19))
    c.closePath()
    c.fillPath()
    let url = URL(fileURLWithPath:CommandLine.arguments[1]).appendingPathComponent("AppIcon60x60@\(scale)x.png")
    let dest = CGImageDestinationCreateWithURL(url as CFURL,"public.png" as CFString,1,nil)!
    CGImageDestinationAddImage(dest,c.makeImage()!,nil)
    precondition(CGImageDestinationFinalize(dest))
}
