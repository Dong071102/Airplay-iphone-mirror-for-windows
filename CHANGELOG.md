# Changelog

## v1.0.5 (2026-12-10)
- **Thiết kế lại hệ thống thông báo HUD**: Chuyển toàn bộ thông báo (thu phóng, trạng thái điều khiển, cảnh báo Bluetooth, lỗi hệ thống) sang dạng viên thuốc kính tối (frosted obsidian pill) căn giữa phía trên theo phong cách macOS/iPadOS, bỏ emoji thô, thay bằng chấm trạng thái vector + thanh đo mức zoom + hiệu ứng mờ dần mượt mà (`smoothstep` 60fps) và không chắn thao tác chuột (`interactable(false)`).

## v1.0.4 (2026-12-10)
- **Zoom 2 chiều khi Fullscreen**: Phóng to (`Touchpad 2 ngón` / `Ctrl + Scroll` / `Ctrl + =`) mở rộng đồng đều cả chiều ngang lẫn chiều dọc tràn dần ra vùng viền đen cho tới khi phủ kín màn hình, giữ nguyên tỷ lệ gốc không bị cắt hẹp.
- **Pan 1:1 & nhận diện vùng trống chính xác**: Tốc độ kéo chuột và giới hạn pan tính theo kích thước hiển thị thực sau khi phóng to; nhấp đúp vùng trống ngoài phần hình đã zoom vẫn thu nhỏ về cửa sổ nổi.

## v1.0.3 (2026-12-10)
- **Nhấp đúp phóng to / thu nhỏ**: Nhấp đúp vào viền (bezel) iPhone/iPad để phóng to Fullscreen; nhấp đúp vào vùng trống tối ngoài màn hình mirror khi đang Fullscreen để thu nhỏ về lại cửa sổ.

## v1.0.2 (2026-12-10)
- **Fullscreen GPU Zoom & Pan**: Hỗ trợ phóng to 100% – 400% trên GPU shader bằng cử chỉ 2 ngón Touchpad (Pinch), `Ctrl + Cuộn chuột`, `Ctrl + = / -`, kéo chuột để pan và `Ctrl + 0` đặt lại.

## v1.0.1 (2026-12-10)
- **Tương thích Laptop & mạng Wi-Fi Public**: Mở quy tắc Windows Firewall cho mọi profile (`profile=any`) trong bộ cài và tự sinh `device_name` + `persistent_id` duy nhất theo từng máy tính để tránh xung đột AirPlay giữa PC và Laptop.

## v1.0.0
- Bản phát hành đầu tiên: AirPlay Screen Mirroring (D3D11 NVDEC + DirectComposition + Catmull-Rom/CAS), âm thanh WASAPI, giao diện khung viền iPhone/iPad, và điều khiển từ xa qua Bluetooth gốc Windows (BLE HID `Ctrl + G` / `F2`).
