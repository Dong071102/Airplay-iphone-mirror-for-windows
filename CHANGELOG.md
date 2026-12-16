# Changelog

## v2.0.6 (2026-12-16)
- **Sửa lỗi treo màn hình / đứng hình khi điện thoại tắt màn hình rồi bật lại (`src/main.rs`, `src/protocol/rtsp.rs`)**:
  - Giữ nguyên bộ giải mã phần cứng D3D11 H.264 và bộ nhớ tham chiếu (DPB) khi nhận gói cấu hình wake-up (`0x16`) cùng phiên và cùng độ phân giải — không gọi `flush()` hay tạo lại MFT và không khóa chờ IDR, giúp giải mã tức thì các P-frame nối tiếp mà iOS gửi sau khi mở khóa màn hình.
  - Bổ sung cơ chế fallback không chờ IDR vô hạn và watchdog tự phục hồi MFT nếu bị kẹt.
  - Xử lý `TEARDOWN` cấp luồng cho cả video (`type: 110`) và audio (`type: 96`) mà vẫn giữ phiên RTSP sống để iOS tự nối lại luồng khi thức dậy.

## v2.0.5 (2026-12-16)
- **Sửa lỗi tự động ngắt kết nối AirPlay sau ~5 giây khi iOS đóng luồng âm thanh (`src/protocol/rtsp.rs`, `src/main.rs`)**:
  - Phân tích body binary plist của gói RTSP `TEARDOWN` (`parse_teardown_stream_types`) để phân biệt giữa **đóng riêng luồng âm thanh** (`streams: [{ type: 96 }]`) và **đóng toàn phiên / luồng video** (`type: 110` hoặc body rỗng).
  - Khi iOS gửi `TEARDOWN` chỉ để đóng luồng Audio lúc rảnh (thường sau ~2.4s không có tiếng), app chỉ dừng luồng audio (`on_audio_teardown`) và giữ nguyên phiên RTSP + Video thay vì ngắt toàn bộ kết nối.
  - Quản lý và dọn gọn task UDP `controlPort` của luồng audio trong `SessionState`, đồng thời tránh gọi trùng `on_teardown` 2 lần khi kết thúc phiên.

## v2.0.4 (2026-12-11)
- **Tương thích Âm thanh & Bluetooth trên các máy cấu hình cũ / Windows 10 (i3, 8GB RAM, driver OEM cũ)**:
  - **Engine WASAPI 4 tầng + Resampler nội bộ (`src/audio/output.rs`)**: Khởi tạo trực tiếp theo định dạng gốc của bộ trộn Windows `GetMixFormat()` (`48kHz / 44.1kHz / 96kHz`, `32-bit Float / 16-bit / 32-bit PCM`, đa kênh) và tự động fallback từ `EVENTCALLBACK` sang chế độ Polling khi gặp driver Realtek/Intel/HDMI cũ trên Windows 10 từ chối `EVENTCALLBACK + AUTOCONVERTPCM`. Hỗ trợ tự nhận lại loa/tai nghe khi cắm nóng (hot-plug).
  - **Bắt buộc mở cả TCP + UDP Firewall trong bộ cài (`installer/setup.iss`)**: Loại bỏ tùy chọn cài non-admin bỏ sót rule Firewall khiến gói **UDP Audio RTP** bị chặn trên Wi-Fi Public.
  - **Tương thích driver Bluetooth cũ & Chẩn đoán phần cứng trực tiếp (`src/control/ble_hid.rs`)**: Tự động fallback từ quảng bá ẩn (`IsDiscoverable = false`) sang quảng bá chuẩn khi driver BT 4.x cũ không hỗ trợ; chuyển Boot characteristics sang không bắt buộc; tự thử lại mỗi 2.5s khi bật Bluetooth hoặc cắm USB Bluetooth 5.0; và hiển thị rõ nguyên nhân nếu máy không có phần cứng Bluetooth hoặc card BT đời cũ thiếu BLE Peripheral Role.

## v2.0.3 (2026-12-11)
- **Tự động thu gọn thanh menu thành nút `⠿` khi màn hình Fullscreen chạm tới thanh menu**:
  - Khi ở chế độ Toàn màn hình mà hình ảnh phản chiếu (xoay ngang hoặc phóng to) chạm vào vùng thanh menu bên phải, thanh menu tự động thu gọn thành nút chấm **`⠿`** nhỏ gọn ở góc trên bên phải để không che nội dung.
  - Bấm vào nút **`⠿`** để xổ dọc toàn bộ thanh chức năng xuống; bấm lại **`⠿`** (hoặc bấm ra vùng ngoài) để thu gọn lại.

## v2.0.2 (2026-12-11)
- **Thanh chức năng dọc góc phải trên cùng khi Toàn màn hình (Fullscreen)**:
  - Giữ nguyên thanh chức năng hàng dọc ở sát góc trên bên phải khi đang phóng toàn màn hình (vẫn có thể ẩn/hiện bằng `Ctrl + B`, bảng Cài đặt tự động mở sát bên trái thanh chức năng không bị đè).
  - Khi ở chế độ toàn màn hình, nút **`✕`** trên thanh chức năng đổi thành **Thu nhỏ về cửa sổ nổi** (thay vì tắt ứng dụng), đồng thời nút `+ / −` điều chỉnh trực tiếp mức zoom hình ảnh Fullscreen.

## v2.0.1 (2026-12-10)
- **Chủ động Ngắt kết nối AirPlay & Bluetooth HID từ phía App để đổi sang thiết bị mới**:
  - **Ngắt AirPlay (`RtspControl::disconnect_active_session`)**: Đóng phiên RTSP + luồng Video/Audio/Timing/Event ngay từ phía Windows, đưa app về màn hình chờ cho thiết bị mới.
  - **Ngắt & Đổi thiết bị Bluetooth HID**: Đóng `GattSession` / `BluetoothLEDevice`, tạm khóa tự động kết nối lại của máy cũ (`muted_ids`) để máy cũ không chiếm lại slot khi bạn đang ghép đôi máy mới, kèm nút **"Kết nối lại máy cũ"** 1 chạm khi muốn quay lại thiết bị cũ.
  - **Nút chuyển nhanh `⏏` trên thanh công cụ bên phải & phím tắt `Ctrl + D`**: 1 chạm ngắt cả AirPlay + Bluetooth hiện tại và mở ngay chế độ ghép đôi BLE 60s cho iPhone/iPad mới; đồng thời có nút **Ngắt AirPlay** và **Ngắt Bluetooth** độc lập trong bảng Cài đặt.

## v2.0.0 (2026-12-10)
- **Kiến trúc Điều khiển Thiết bị Thế hệ 2 (Zero-Bufferbloat Adaptive BLE Pacer + 1ms Scheduler)**:
  - **Thuật toán điều tiết thích ứng kiểu BBR (`11.25ms – 36ms`)**: Tự động đo thời gian phản hồi thực tế của hàng đợi HCI `bthserv` (`tx_rtt`) theo từng micro-giây. Khi USB Bluetooth (như Realtek RTL8761B đang chia sẻ băng tần với bàn phím BLE + Bluetooth Classic) chạm ngưỡng đầy hàng đợi HCI (`>= 7.5ms`), hệ thống tự xả sạch hàng đợi tồn đọng về **0 gói** (`drain_extra_us`) và khóa nhịp gửi khớp chính xác với tốc độ thoát sóng thực tế của phần cứng — loại bỏ hoàn toàn hiện tượng nghẽn 300–500ms bufferbloat của nhịp cố định `8ms`.
  - **Kích hoạt bộ định thời hạt nhân 1.0ms (`timeBeginPeriod(1)`)**: Triệt tiêu độ trễ ngủ `15.625ms` mặc định của Windows Kernel trên luồng `ble-hid`.
  - **Tăng `MOUSE_IN_FLIGHT_WATCHDOG_MS` lên `450ms`**: Tôn trọng tuyệt đối cơ chế backpressure phần cứng của `bthserv`, không bao giờ chèn đè gói khi radio đang bận.
  - **Tối ưu đường về Video AirPlay & Luồng RawInput**: Bọc luồng TCP Video bằng `BufReader 256KB`, gộp burst khung hình Wi-Fi trên luồng `nvdec-decoder` để luôn hiển thị khung hình mới nhất không trễ nhịp, và lưu cache mesh HUD `egui` khi đang `Ctrl+G` giúp luồng chính rảnh 100% cho chuột 1000Hz.

## v1.0.10 (2026-12-10)
- **Tối ưu độ mượt khi di chuyển chuột (125Hz / 8ms)**:
  - Hạ chu kỳ điều tiết BLE HID từ `15ms` xuống `8ms` (~125Hz) để loại bỏ hiện tượng lệch pha/khựng khung hình với chu kỳ sóng BLE 11.25–15ms trên iOS/iPadOS (mỗi chu kỳ sóng đều có gói mới nhất, mượt cho cả màn 60Hz & 120Hz ProMotion mà vẫn không gây ứ đọng `bthserv`).
  - Bỏ lớp nén đường cong chuột kép (`apply_pointer_curve`), trả về delta tuyến tính 1:1 để iOS/iPadOS tự áp dụng gia tốc chuột gốc nhạy và mượt hơn.

## v1.0.9 (2026-12-10)
- **Triệt tiêu hoàn toàn độ trễ chuột 2 giây & hiện tượng trôi chuột sau khi dừng tay**:
  - Bổ sung bộ điều tiết nhịp phát BLE HID (`MIN_MOUSE_INTERVAL = 15ms`, ~66.7Hz khớp với chu kỳ sóng BLE HOGP 15ms trên iOS/iPadOS và 60fps AirPlay). Trước đây `NotifyValueForSubscribedClientAsync` trả về sau ~1.6ms ngay khi nạp vào hàng đợi `bthserv` (chưa phát qua sóng), khiến chuột 1000Hz bơm ~600 gói/giây gây tắc nghẽn FIFO 2 giây trên Realtek RTL8761B.
  - Gộp toàn bộ chuyển động chuột trong mỗi 15ms thành đúng 1 gói tươi nhất (độ trễ thực ~15ms, dừng tay là con trỏ dừng tức thì; thao tác click vẫn gửi ngay 0ms).

## v1.0.8 (2026-12-10)
- **Sửa lỗi chuột trên iPhone tự di chuyển & ngắt kết nối sau 60s ghép đôi**:
  - Không gọi `StopAdvertising()` khi đang có thiết bị kết nối (chỉ chuyển lại chế độ ẩn khi không còn thiết bị kết nối, tránh làm rớt kết nối BLE giữa chừng).
  - Thêm `DiscreteHidEvent::ResetMotion` xóa sạch bộ đệm `dx/dy/wheel/pan` trên từng client khi vào và thoát `Ctrl+G`, đồng thời thay cú lắc `+14 / -14` bằng 1px wake nudge tránh nhảy con trỏ.
  - Lọc bỏ delta ảo trong 45ms đầu sau khi bấm `Ctrl+G`, chỉ nhận `MouseMotion` khi cửa sổ đang focus, và chặn các gói tọa độ tuyệt đối bất thường (`> 400px`) từ driver HID ảo (Corsair iCUE/tablet).

## v1.0.7 (2026-12-10)
- **Sửa lỗi đã nối Bluetooth trên Windows nhưng app báo chưa có BLE HID**:
  - Thêm chế độ **Ghép đôi BLE HID thông minh (60 giây)** (`IsDiscoverable(true)` tạm thời, tự động tắt ngay khi iPhone/iPad ghép đôi thành công hoặc hết 60s) để iPhone/iPad tạo liên kết BLE HOGP (`BTHLE`) thay vì chỉ nối Bluetooth Classic (`BTHENUM`), mà vẫn không sinh thêm thiết bị Bluetooth thừa.
  - Tự động kích hoạt chế độ ghép đôi 60s khi nhấn `Ctrl+G` lúc chưa có thiết bị BLE HID, và thêm nút **"Ghép đôi iPhone/iPad (60s)"** có đếm ngược trong Cài đặt.
  - Khôi phục `GattProtectionLevel::Plain` cho `ProtocolMode (0x2A4E)` và `HidControlPoint (0x2A4C)` theo chuẩn HIDS `WriteWithoutResponse` (giữ nguyên `EncryptionRequired` cho `ReportMap` và toàn bộ Input/Output Report).

## v1.0.6 (2026-12-10)
- **Tương thích iPhone & iPad toàn diện**: Bổ sung cuộn ngang (`AC Pan 0x0238`) trên chuẩn 8-bit iOS AssistiveTouch, tách riêng trạng thái kết nối chuột/phím (nhắc bật AssistiveTouch trên iPhone nếu thiếu chuột), lọc `key-repeat` từ Windows tránh nghẽn BLE, chống dính phím `Ctrl`/`⌘` & `Alt+Tab`, cập nhật `ClipCursor` khi chuyển `F11` Fullscreen, bổ sung `F1–F12`, `Insert`, `Numpad`, và tùy chọn `Ctrl → ⌘ Command` + tốc độ cuộn.
- **Gia cố Bảo mật & An toàn**: Bắt buộc mã hóa (`EncryptionRequired`) cho `ProtocolMode (0x2A4E)` và `HidControlPoint (0x2A4C)`, kiểm tra độ dài gói GATT write, giới hạn hàng đợi sự kiện (`256`), thêm công tắc bật/tắt dịch vụ Bluetooth HID chủ động trong Cài đặt, và thêm guard `Drop` + panic hook luôn nhả `ClipCursor(None)`.
- **Tối ưu Tốc độ & Độ trễ**: Giảm watchdog phục hồi lỗi gói chuột từ `200ms` xuống `45ms`, gửi Keyboard/Consumer theo từng client đã subscribe thay vì broadcast mù, và bổ sung đường cong chuột mượt cho RawInput DPI cao.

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
