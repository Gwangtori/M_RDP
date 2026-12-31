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

// GPU 결과는 CPU 결과와 거의 같고, 여백과 가장자리를 섞지 않아야 한다.
for (width, height, w, h) in [(1080,1196,1080,700), (1280,800,1224,800), (2560,1440,2216,1440), (2560,1600,2456,1600)] {
    let x = (width-w)/2, y = (height-h)/2
    let scaler = DesktopResampler(width: width, height: height, rect: CGRect(x:x,y:y,width:w,height:h))!
    var pixels: CVPixelBuffer!
    CVPixelBufferCreate(nil, native.0, native.1, kCVPixelFormatType_32BGRA,
        [kCVPixelBufferIOSurfacePropertiesKey: [:], kCVPixelBufferMetalCompatibilityKey: true] as CFDictionary, &pixels)
    CVPixelBufferLockBaseAddress(pixels, [])
    let base = CVPixelBufferGetBaseAddress(pixels)!, stride = CVPixelBufferGetBytesPerRow(pixels)
    for row in 0..<native.1 { for col in 0..<native.0 {
        // 색을 채널마다 다르게 해서 순서가 뒤바뀌면 드러나게 한다.
        let ink = row > 200 && row < native.1-200 && col > 200 && col < native.0-200 && (col/3 + row/25) % 5 == 0
        base.storeBytes(of: ink ? UInt32(0xff203040) : UInt32(0xffe0d0c0), toByteOffset: row*stride+col*4, as: UInt32.self)
    } }
    let cpu = scaler.render(base, sourceWidth: native.0, sourceHeight: native.1, stride: stride)!
    guard let frame = scaler.render(pixels) else { fatalError("GPU 축소 안 됨") }
    let gpu = frame.pixels
    // 들고 있는 화면은 다음 화면을 그려도 그대로여야 하고, 놓은 버퍼는 다시 쓰여야 한다.
    do {
        let before = Data(bytes: gpu, count: width*height*4)
        var other: CVPixelBuffer!
        CVPixelBufferCreate(nil, native.0, native.1, kCVPixelFormatType_32BGRA,
            [kCVPixelBufferIOSurfacePropertiesKey: [:], kCVPixelBufferMetalCompatibilityKey: true] as CFDictionary, &other)
        var next = scaler.render(other)
        let address = next!.pixels
        precondition(address != gpu && before == Data(bytes: gpu, count: width*height*4), "들고 있던 화면이 바뀜")
        // 바로 앞 화면은 비교하려고 들고 있으므로 버퍼 두 개를 번갈아 쓴다.
        next = nil
        next = scaler.render(other)
        next = nil
        next = scaler.render(other)
        precondition(next!.pixels == address, "버퍼를 다시 쓰지 않음")
    }
    // GPU가 알려 준 바뀐 타일은 실제로 비교한 것과 똑같아야 한다.
    do {
        let across = (width+63)/64, down = (height+63)/64
        let fresh = DesktopResampler(width: width, height: height, rect: CGRect(x:x,y:y,width:w,height:h))!
        var before = fresh.render(pixels)!
        precondition(before.changed == nil)
        var seen = 0
        for step in 0..<40 {
            // 점 하나부터 큰 네모까지, 가장자리도 지나게 바꾼다. 네 번에 한 번은 그대로 둔다.
            if step % 4 != 3 {
                let side = [1, 7, 90][step % 3], cx = (step*977) % (native.0-side+1), cy = (step*613) % (native.1-side+1)
                for row in cy..<cy+side { for col in cx..<cx+side {
                    base.storeBytes(of: UInt32(0xff000000) | UInt32(step*123457 & 0xffffff), toByteOffset: row*stride+col*4, as: UInt32.self)
                } }
            }
            let now = fresh.render(pixels)!
            var want = [UInt8](repeating: 0, count: across*down)
            for ty in 0..<down { for tx in 0..<across {
                for py in ty*64..<min(height, ty*64+64) {
                    let o = (py*width+tx*64)*4, n = (min(width, tx*64+64)-tx*64)*4
                    if memcmp(before.pixels+o, now.pixels+o, n) != 0 { want[ty*across+tx] = 1; break }
                }
            } }
            precondition(now.changed! == want, "바뀐 타일이 다름: \(width)x\(height) \(step)번째")
            seen += want.reduce(0) { $0 + Int($1) }
            before = now
        }
        precondition(seen > 30)
    }
    var worst = 0, sum = 0.0
    for i in 0..<width*height { for c in 0..<3 {
        let px = i % width, py = i / width
        let d = abs(Int(cpu.load(fromByteOffset:i*4+c, as:UInt8.self)) - Int(gpu.load(fromByteOffset:i*4+c, as:UInt8.self)))
        if px < x || px >= x+w || py < y || py >= y+h || px < x+8 || px >= x+w-8 || py < y+8 || py >= y+h-8 {
            precondition(d <= 1, "여백이나 가장자리가 다름 (\(px),\(py)): \(d)")
        }
        worst = max(worst, d); sum += Double(d*d)
    } }
    let psnr = 10*log10(65025/(sum/Double(width*height*3)))
    precondition(psnr > 50, "GPU와 CPU 결과가 다름: \(psnr)")
    func time(_ f: () -> Void) -> Double { let t = Date(); for _ in 0..<20 { f() }; return Date().timeIntervalSince(t)*50 }
    print(width, height, String(format: "PSNR %.1f 최대 %d, GPU %.1fms CPU %.1fms", psnr, worst, time { _ = scaler.render(pixels) },
        time { _ = scaler.render(base, sourceWidth: native.0, sourceHeight: native.1, stride: stride) }))
    CVPixelBufferUnlockBaseAddress(pixels, [])
    withExtendedLifetime(frame) {}
}
