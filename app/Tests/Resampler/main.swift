// swiftc -O app/Sources/MRDP/DesktopResampler.swift app/Tests/Resampler/main.swift -o /tmp/check-scale
import Foundation
import Accelerate

for (width, height, w, h) in [(1364,768,1176,768), (1080,1196,1080,700), (1732,1074,1648,1074)] {
    let x = (width - w) / 2, y = (height - h) / 2
    let scaler = DesktopResampler(width: width, height: height, rect: CGRect(x:x,y:y,width:w,height:h))!
    let stride = 2*w*4+64
    let src = UnsafeMutableRawPointer.allocate(byteCount: stride*2*h, alignment: 64)
    defer { src.deallocate() }
    for row in 0..<2*h {
        for col in 0..<2*w {
            let ink = (col % 16 == 7 || col % 16 == 8) && row > h
            src.storeBytes(of: ink ? UInt32(0xff222222) : UInt32(0xffeeeeee),
                           toByteOffset: row*stride+col*4, as: UInt32.self)
        }
    }
    let start = Date()
    for _ in 0..<10 {
        let dst = scaler.render(src, sourceWidth: 2*w, sourceHeight: 2*h, stride: stride)!
        func sample(_ a: Int, _ b: Int) -> Int {
            Int(dst.load(fromByteOffset:(b*width+a)*4, as:UInt8.self))
        }
        precondition(sample(x,y)==238 && sample(x+w-1,y)==238)
        if x > 0 { precondition(sample(x-1,y)==0 && sample(x+w,y)==0) }
        if y > 0 { precondition(sample(x,y-1)==0 && sample(x,y+h)==0) }
        precondition(sample(x+3,y+h-2)<160 && sample(x+4,y+h-2)<160)
    }
    print(width, height, "ms/frame", Date().timeIntervalSince(start)*100)
}

// Actual Mac backing size at 1800×1169 points. Include thin vertical stems
// and neutral fields, with non-integral ratios and padding on both axes.
let native = (3600, 2338)
for (width, height, w, h) in [(1080,1196,1080,700), (1280,800,1224,800),
                               (1732,1074,1648,1074),
                               (1920,1080,1656,1080), (2560,1440,2216,1440),
                               (3440,1440,2216,1440), (3840,2160,3320,2160)] {
    let x = (width-w)/2, y = (height-h)/2
    let rect = CGRect(x:x,y:y,width:w,height:h)
    let size = DesktopResampler.sourceSize(pixelWidth:native.0, pixelHeight:native.1, rect:rect)!
    precondition(size == native)
    let scaler = DesktopResampler(width:width, height:height, rect:rect)!
    let stride = size.0*4+64
    let src = UnsafeMutableRawPointer.allocate(byteCount:stride*size.1, alignment:64)
    defer { src.deallocate() }
    for col in 0..<size.0 {
        let ink = col >= 40 && col < size.0-40 && (col % 20 == 9 || col % 20 == 10)
        src.storeBytes(of:ink ? UInt32(0xff222222) : UInt32(0xffeeeeee),toByteOffset:col*4,as:UInt32.self)
    }
    for row in 1..<size.1 { memcpy(src.advanced(by:stride*row),src,size.0*4) }
    let start = Date()
    var worst = 0
    for _ in 0..<10 {
        let dst = scaler.render(src, sourceWidth:size.0, sourceHeight:size.1, stride:stride)!
        func sample(_ a:Int,_ b:Int) -> Int {
            Int(dst.load(fromByteOffset:(b*width+a)*4,as:UInt8.self))
        }
        precondition(sample(x,y) == 238 && sample(x+w-1,y+h-1) == 238)
        if x > 0 { precondition(sample(x-1,y)==0 && sample(x+w,y)==0) }
        if y > 0 { precondition(sample(x,y-1)==0 && sample(x,y+h)==0) }
        for i in 2..<178 {
            let pos = x+(20*i+10)*w/size.0
            worst = max(worst, min(sample(pos-1,y),sample(pos,y)))
        }
    }
    print(width,height,"faintest stem",worst,"ms/frame",Date().timeIntervalSince(start)*100)
    precondition(worst < 190)
}
precondition(DesktopResampler.sourceSize(pixelWidth:3600,pixelHeight:2338,
    rect:CGRect(x:0,y:0,width:3600,height:2338)) == nil)
