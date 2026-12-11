# AirPlay Mirroring for Windows

Ứng dụng nhận **AirPlay Screen Mirroring & Điều khiển từ xa (BLE HID)** độ trễ siêu thấp viết bằng **Rust** dành cho **Windows 11**, tối ưu mượt mà cho **iPhone** và **iPad**.

## Tính năng nổi bật

- **Hiển thị siêu nét & độ trễ thấp**: Giải mã phần cứng GPU (**D3D11 / NVDEC**) kết hợp **DirectComposition** (`Present(0)`), bộ lọc **Catmull-Rom 5-Tap Bicubic** + **CAS Sharpening** giúp chữ sắc nét, không xé hình.
- **Giao diện khung viền Apple (Device Shell)**: Tự động nhận diện iPhone / iPad (dọc & ngang) để hiển thị khung viền nổi gọn gàng kèm thanh công cụ bên phải.
- **Điều khiển iPhone / iPad thế hệ 2 qua Bluetooth gốc Windows (Zero-Bufferbloat Adaptive BLE HID)**:
  - Bộ điều tiết sóng thích ứng kiểu BBR (`11.25ms – 36ms`) + định thời hạt nhân `1.0ms` (`timeBeginPeriod(1)`) tự động loại bỏ hiện tượng nghẽn hàng đợi HCI (`bufferbloat`) ngay cả trên USB Bluetooth chia sẻ nhiều thiết bị.
  - Chế độ ghép đôi BLE HID thông minh 60 giây (tự ẩn sau khi ghép đôi để không sinh thiết bị Bluetooth thừa), hỗ trợ cuộn dọc + cuộn ngang (`AC Pan`), phím `F1–F12` / `Numpad`, và chuyển đổi `Ctrl → ⌘ Command`.
  - Chủ động **ngắt kết nối AirPlay & Bluetooth từ phía App** (nút `⏏` hoặc `Ctrl + D`) để chuyển nhanh sang iPhone/iPad mới.
- **Âm thanh WASAPI**: Đồng bộ âm thanh trực tiếp qua Windows Audio Session API.
- **Phóng to Fullscreen, Thanh menu thông minh & Zoom 2 chiều**:
  - **Nhấp đúp vào viền máy** để phóng to Fullscreen; **nhấp đúp vào vùng trống tối** (hoặc bấm `✕` trên thanh menu khi đang Fullscreen) để thu nhỏ về lại cửa sổ.
  - Thanh chức năng dọc giữ ở góc trên bên phải khi Fullscreen và **tự động thu gọn thành nút `⠿`** khi hình ảnh chạm tới vùng menu để không che nội dung.
  - Hỗ trợ **Zoom GPU 100% – 400% mở rộng đều cả 2 chiều** bằng **Touchpad 2 ngón (Pinch)**, **`Ctrl + Cuộn chuột`**, hoặc **`Ctrl + = / -`**; kéo chuột để di chuyển (Pan) và **`Ctrl + 0`** để đặt lại.

## Phím tắt

| Phím tắt | Chức năng |
| --- | --- |
| `Ctrl + G` | Bật / tắt điều khiển chuột & bàn phím sang iPhone/iPad |
| `Esc` | Thoát chế độ điều khiển |
| `F2` | Bật / tắt bàn phím ảo trên iOS/iPadOS |
| `Ctrl + D` | Ngắt AirPlay & Bluetooth hiện tại để chuyển sang thiết bị mới |
| `Ctrl + B` | Ẩn / hiện thanh chức năng bên phải |
| `F11` | Bật / tắt toàn màn hình (Fullscreen) |
| `Nhấp đúp viền máy` | Phóng to toàn màn hình |
| `Nhấp đúp vùng trống (Fullscreen)` | Thu nhỏ về cửa sổ nổi |
| `Ctrl + Cuộn` / `Pinch 2 ngón` | Zoom màn hình khi đang Fullscreen (100% – 400%) |
| `Ctrl + 0` | Đặt lại zoom về 100% |
| `Ctrl + ,` | Mở / đóng Cài đặt |
| `Ctrl + M` | Tắt / bật âm thanh |
| `Ctrl + T` | Luôn nổi trên cùng (Always on Top) |

## Cài đặt nhanh

Tải bản cài đặt mới nhất tại mục **[Releases](../../releases)**:
- `AirPlayMirroring-Setup-<version>.exe` — Bộ cài đặt Windows (tự động mở Windows Firewall cho mạng Wi-Fi / LAN).
- `airplay-win-<version>.exe` — Bản chạy trực tiếp không cần cài đặt.

## Build từ mã nguồn

Yêu cầu: Windows 11 (x64), Rust toolchain (`msvc`), Visual Studio Build Tools (C++), và (tùy chọn) Inno Setup 6 để đóng gói bộ cài.

```powershell
# Chạy unit test
cargo test

# Build bản release
cargo build --release

# Đóng gói bộ cài Windows (Inno Setup 6)
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" .\installer\setup.iss
```
