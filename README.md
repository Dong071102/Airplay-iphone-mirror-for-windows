# AirPlay Mirroring for Windows

Ứng dụng nhận **AirPlay Screen Mirroring & Điều khiển từ xa (BLE HID)** độ trễ siêu thấp viết bằng **Rust** dành cho **Windows 11**, tối ưu mượt mà cho **iPhone** và **iPad**.

## Tính năng nổi bật

- **Hiển thị siêu nét & độ trễ thấp**: Giải mã phần cứng GPU (**D3D11 / NVDEC**) kết hợp **DirectComposition** (`Present(0)`), bộ lọc **Catmull-Rom 5-Tap Bicubic** + **CAS Sharpening** giúp chữ sắc nét, không xé hình.
- **Giao diện khung viền Apple (Device Shell)**: Tự động nhận diện iPhone / iPad (dọc & ngang) để hiển thị khung viền nổi gọn gàng kèm thanh công cụ bên phải.
- **Điều khiển iPhone / iPad qua Bluetooth gốc Windows (BLE HID)**:
  - Sử dụng kết nối Bluetooth gốc của Windows 11 (không tạo thiết bị ảo trùng lặp).
  - Bật/tắt chế độ điều khiển bằng **`Ctrl + G`** (thoát bằng `Esc` hoặc `Ctrl + G`), không tự chiếm chuột khi click nhầm.
  - Hỗ trợ phím tắt **`F2`** bật/tắt bàn phím ảo trên iOS/iPadOS.
- **Âm thanh WASAPI**: Đồng bộ âm thanh trực tiếp qua Windows Audio Session API.
- **Phóng to Fullscreen & Zoom 2 chiều**:
  - **Nhấp đúp vào viền máy** để phóng to Fullscreen; **nhấp đúp vào vùng trống tối** ngoài màn hình khi đang Fullscreen để thu nhỏ về lại cửa sổ.
  - Hỗ trợ **Zoom GPU 100% – 400% mở rộng đều cả 2 chiều** bằng **Touchpad 2 ngón (Pinch)**, **`Ctrl + Cuộn chuột`**, hoặc **`Ctrl + = / -`**; kéo chuột để di chuyển (Pan) và **`Ctrl + 0`** để đặt lại.

## Phím tắt

| Phím tắt | Chức năng |
| --- | --- |
| `Ctrl + G` | Bật / tắt điều khiển chuột & bàn phím sang iPhone/iPad |
| `Esc` | Thoát chế độ điều khiển |
| `F2` | Bật / tắt bàn phím ảo trên iOS/iPadOS |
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
