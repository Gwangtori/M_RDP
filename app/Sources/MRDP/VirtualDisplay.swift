import CoreGraphics
import Foundation

/// 노트북 덮개를 닫으면 내장 화면이 꺼져 캡처할 화면이 없어진다.
/// 그동안 가상 화면을 하나 만들어 두면 macOS가 창을 그 화면으로 옮기고, 앱은 그 화면을 보낸다.
/// 가상 화면은 이 앱 프로세스가 살아 있는 동안만 존재한다 (앱이 꺼지면 같이 사라짐).
///
/// CoreGraphics의 CGVirtualDisplay는 공개 헤더가 없는 클래스라 실행 중에 찾아서 부른다.
/// 클래스가 없거나 모양이 바뀐 macOS에서는 만들지 못하고 false를 돌려준다 (앱은 계속 동작).
@MainActor
final class VirtualDisplay {
    private var display: NSObject?
    private(set) var displayID: CGDirectDisplayID?
    private var serial = 1

    /// width, height: 포인트 크기 (예: 1512x982). Retina처럼 2배 픽셀로 만든다.
    func create(width: Int, height: Int) -> Bool {
        if display != nil { return true }
        guard let descClass = NSClassFromString("CGVirtualDisplayDescriptor") as? NSObject.Type,
              let displayClass = NSClassFromString("CGVirtualDisplay") as? NSObject.Type,
              let settingsClass = NSClassFromString("CGVirtualDisplaySettings") as? NSObject.Type,
              let modeClass = NSClassFromString("CGVirtualDisplayMode") as? NSObject.Type
        else { return false }

        let desc = descClass.init()
        desc.setValue(DispatchQueue.main, forKey: "queue")
        desc.setValue("M_RDP 가상 화면", forKey: "name")
        desc.setValue(width * 2, forKey: "maxPixelsWide")
        desc.setValue(height * 2, forKey: "maxPixelsHigh")
        // 대략 14인치 노트북 크기 (DPI 계산용)
        desc.setValue(NSValue(size: NSSize(width: Double(width) * 0.2, height: Double(height) * 0.2)), forKey: "sizeInMillimeters")
        desc.setValue(0x3D9E, forKey: "vendorID")
        desc.setValue(0x1234, forKey: "productID")
        desc.setValue(serial, forKey: "serialNum")

        typealias InitDesc = @convention(c) (AnyObject, Selector, AnyObject) -> Unmanaged<AnyObject>?
        typealias InitMode = @convention(c) (AnyObject, Selector, UInt32, UInt32, Double) -> Unmanaged<AnyObject>?
        typealias Apply = @convention(c) (AnyObject, Selector, AnyObject) -> Bool

        func alloc(_ cls: NSObject.Type) -> AnyObject? {
            (cls as AnyObject).perform(NSSelectorFromString("alloc"))?.takeUnretainedValue()
        }
        func imp<T>(_ obj: AnyObject, _ name: String, _: T.Type) -> (Selector, T)? {
            let sel = NSSelectorFromString(name)
            guard obj.responds(to: sel), let m = class_getMethodImplementation(object_getClass(obj), sel) else { return nil }
            return (sel, unsafeBitCast(m, to: T.self))
        }

        func mode(_ w: Int, _ h: Int) -> AnyObject? {
            guard let raw = alloc(modeClass),
                  let (sel, f) = imp(raw, "initWithWidth:height:refreshRate:", InitMode.self) else { return nil }
            return f(raw, sel, UInt32(w), UInt32(h), 60)?.takeRetainedValue()
        }

        guard let raw = alloc(displayClass),
              let (initSel, initFn) = imp(raw, "initWithDescriptor:", InitDesc.self),
              let d = initFn(raw, initSel, desc)?.takeRetainedValue() as? NSObject,
              let id = (d.value(forKey: "displayID") as? NSNumber)?.uint32Value, id != 0
        else { return false }

        let settings = settingsClass.init()
        settings.setValue(1, forKey: "hiDPI")
        guard let m2 = mode(width * 2, height * 2), let m1 = mode(width, height) else { return false }
        settings.setValue([m2, m1], forKey: "modes")
        guard let (applySel, applyFn) = imp(d, "applySettings:", Apply.self), applyFn(d, applySel, settings) else {
            return false
        }
        display = d
        displayID = id
        return true
    }

    /// 새 가상 화면을 먼저 만들고 옛것을 없앤다. 그 사이 화면이 하나도 없으면 Mac이 잠들 수 있다.
    func replace(width: Int, height: Int) -> Bool {
        guard let old = display, let oldID = displayID else { return false }
        display = nil
        displayID = nil
        serial = serial == 1 ? 2 : 1
        if create(width: width, height: height) { return true }
        serial = serial == 1 ? 2 : 1
        display = old
        displayID = oldID
        return false
    }

    func destroy() {
        display = nil
        displayID = nil
    }
}
