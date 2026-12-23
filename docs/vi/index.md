# CIRNET Toolchains

[English](../en/index.md) · [README](../../README.md)

## Thiết lập Windows x64

Chọn thư mục cục bộ thuộc quyền người dùng để lưu client, các bản cài, bộ nhớ đệm, nhật ký và trạng thái JSON. Mặc định là `%LOCALAPPDATA%\CIRNETLAB\Toolchains`. Truyền thư mục `tools-environment` hiện có qua `-ExistingRoot` để tìm tệp thực thi tại đó. Bootstrap có thể suy ra đường dẫn từ cách bố trí checkout CIRNET thông thường. Chủ sở hữu tiếp tục quản lý các checkout mã nguồn và thư mục cài đặt hiện có.

```powershell
$setup = .\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash -ExistingRoot $existingTools
$env:CIRNET_TOOLCHAINS_EXE = $setup.executable
$env:CIRNET_TOOLCHAINS_ROOT = $setup.root
```

Tệp thực thi dựng sẵn có SHA-256 khớp giá trị đã rà soát chạy được khi máy chưa cài Rust hoặc CIRNET CLI. Để build từ mã nguồn, chạy `Setup.ps1` với MSVC Build Tools x64 và Windows SDK. Script tái sử dụng bản Rust ghim trong [rust-toolchain.toml](../../rust-toolchain.toml). Nếu thiếu Rust, truyền tệp rustup-init cục bộ đã rà soát và SHA-256 bằng `-Rustup` và `-RustupSha256`. Bootstrap dùng thư mục riêng cho Rust và Cargo của bản cài đó, đồng thời giữ nguyên PATH toàn cục và thiết lập hồ sơ người dùng. Thêm `-Offline` để bootstrap từ mã nguồn khi đã có Rust tương thích và các phụ thuộc Cargo trong bộ nhớ đệm.

## Phân giải và cấp phát

Chạy `cnl tools resolve --repository <checkout>` để xem phiên bản, đường dẫn tệp thực thi và SHA-256 của từng công cụ. Manifest của kho mã cung cấp các điều kiện Cargo, Go, Node và CMake được hỗ trợ. Bản khóa còn ghi mã băm của manifest, thứ tự PATH và biến môi trường có phạm vi. Xem các bước bằng `cnl tools preview --repository <checkout> setup`, rồi truyền mã băm vào `cnl tools setup --repository <checkout> --preview-id <fingerprint>` để đưa vào hàng đợi. Tác vụ tiếp tục chạy sau khi đóng CLI. Dùng mã được trả về với `cnl tools job`, `logs` hoặc `cancel`.

Tác vụ đã dừng, bị gián đoạn hoặc thất bại vẫn giữ hồ sơ và nhật ký. Xem trước lại thao tác ban đầu với cùng thiết lập ngoại tuyến rồi truyền mã băm vào `cnl tools recover <id> --preview-id <fingerprint>`. Toolchains tái sử dụng công cụ tương thích hiện có. Tác vụ thành công lưu bản khóa JSON trong `environments`.

Danh mục đi kèm Windows x64 cấp phát bản portable của [Node.js 26.12.1](https://nodejs.org/en/blog/release/v26.12.1/) và [Go 1.26.2](https://go.dev/dl/#go1.26.2). Bộ nhớ đệm lấy SHA-256 đã rà soát làm tên tệp. Cấp phát portable ngoại tuyến cần dữ liệu đã xác minh trong `cache`. Toolchains chuẩn bị và xác minh tệp thực thi trước khi công bố bản cài mới. Biên nhận lưu danh tính của gói và tệp thực thi. Cập nhật và sửa chữa giữ lại các bản cài trước.

Đặt `existing_root` trong `config.json` hoặc đặt `CIRNET_TOOLCHAINS_EXISTING_ROOT` trước khi khởi động dịch vụ. Bảng `executables` tùy chọn chứa đường dẫn tuyệt đối của công cụ theo mã. Bảng `packages` tùy chọn ghi đè các mục đi kèm cho mỗi công cụ được khai báo theo [định dạng manifest](../../registry/windows-x64.json). Mục đã rà soát có thể dùng `official_installer` với gói HTTPS và đối số cố định, `winget` với mã gói và phiên bản chính xác, `cargo_source` với đường dẫn mã nguồn tuyệt đối, mã băm `Cargo.lock` và đường dẫn tệp thực thi tương đối, hoặc `manual` với hướng dẫn. Ba loại đầu cần người vận hành dùng `--allow-installer` khi gửi bản xem trước đã rà soát. Cấu hình đường dẫn tệp thực thi cho bản cài bên ngoài khi cần. Thực hiện thao tác cần quyền nâng cao qua quy trình của nhà phát hành. Visual Studio, Windows SDK, Qt và bộ FPGA đã ghim là điều kiện do chủ sở hữu quản lý.

## Client công khai

Chạy `cirnet-toolchains request [--start]`, gửi một yêu cầu JSON UTF-8 vào stdin rồi đóng luồng vào. Client trả về một phản hồi JSON. Ví dụ `{"version":1,"request":{"action":"status"}}`. Phản hồi thành công chứa `version`, `ok` và `result`. Phản hồi lỗi chứa `version`, `ok` và đối tượng `error` với `code` và `message`. [Mã nguồn giao thức](../../src/protocol.rs) mô tả đầy đủ thao tác và trường dữ liệu.

Giao thức dùng Named Pipe cục bộ với độ dài khung 32 bit little-endian, JSON UTF-8 và giới hạn 1 MiB. Quyền truy cập Windows giới hạn điểm cuối cho người dùng chạy dịch vụ và từ chối máy khách từ xa. Dịch vụ chạy với quyền người dùng tiêu chuẩn và mặc định tự dừng sau 120 giây rảnh. Đặt `CIRNET_TOOLCHAINS_IDLE_SECONDS` trước khi khởi động để thay đổi thời gian chờ. Dịch vụ tuần tự hóa việc cài đặt và vẫn trả lời các yêu cầu về trạng thái, tiến độ và hủy trong khi tác vụ đang chạy.
