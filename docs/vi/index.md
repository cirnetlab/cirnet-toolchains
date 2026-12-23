# CIRNET Toolchains

[English](../en/index.md) · [README](../../README.md)

## Thiết lập Windows x64

Chọn thư mục cục bộ thuộc quyền người dùng để lưu client, các bản cài, bộ nhớ đệm, nhật ký và trạng thái JSON. Thư mục trạng thái mặc định là `%LOCALAPPDATA%\CIRNETLAB\Toolchains`. Dùng `-ManagedRoot` để chọn một thư mục cục bộ có sẵn như `tools-environment` của nhóm và `-ExistingRoot` để tìm các tệp thực thi hiện có. Các bản cài mới và gói tải về nằm trong thư mục con `.cirnet-toolchains` của thư mục quản lý. Tác vụ, nhật ký và client vẫn nằm ở thư mục trạng thái. Toolchains vẫn có thể tái sử dụng các bản cài và bộ nhớ đệm đã xác minh ở thư mục trạng thái. Bootstrap có thể suy ra đường dẫn từ cách bố trí checkout CIRNET thông thường. Chủ sở hữu tiếp tục quản lý các checkout mã nguồn và thư mục cài đặt hiện có.

```powershell
$setup = .\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash -ExistingRoot $existingTools -ManagedRoot $existingTools
$env:CIRNET_TOOLCHAINS_EXE = $setup.executable
$env:CIRNET_TOOLCHAINS_ROOT = $setup.root
```

Tệp thực thi dựng sẵn có SHA-256 khớp giá trị đã rà soát chạy được khi máy chưa cài Rust hoặc CIRNET CLI. Để build từ mã nguồn, chạy `Setup.ps1` với MSVC Build Tools x64 và Windows SDK. Script tái sử dụng bản Rust ghim trong [rust-toolchain.toml](../../rust-toolchain.toml). Tệp dựng sẵn và rustup đều nhận tệp cục bộ hoặc URL HTTPS kèm SHA-256 đã rà soát độc lập. Trên máy mới, dùng bản dựng sẵn để khởi tạo dịch vụ hoặc truyền `-Rustup` và `-RustupSha256` để cấp phát bản Rust đã ghim và các thành phần bắt buộc. Build từ mã nguồn cần Visual Studio x64 C++ Build Tools và Windows SDK. Dùng trình cài đặt của nhà phát hành nếu hệ thống còn thiếu các điều kiện này. Bootstrap dùng thư mục riêng cho Rust và Cargo của bản cài đó, đồng thời giữ nguyên PATH toàn cục và thiết lập hồ sơ người dùng. Thêm `-Offline` để bootstrap từ mã nguồn khi đã có Rust tương thích và các phụ thuộc Cargo trong bộ nhớ đệm.

## Thiết lập một kho mã

Chạy `Setup.ps1 -Repository <checkout>` từ checkout Toolchains đã rà soát. Script dùng lại thiết lập lưu trữ đã lưu và thư mục `tools-environment` khi phát hiện được. Để chọn thư mục khác trong lần đầu, truyền `-ManagedRoot`. Lệnh xác minh và kích hoạt client, phân giải checkout, cấp phát công cụ tương thích và trả mã tác vụ cùng trạng thái sẵn sàng cho từng kho.

Truyền bản dựng sẵn đã rà soát độc lập bằng `-Prebuilt`, `-PrebuiltSha256` và phiên bản qua `-PrebuiltVersion` nếu khác phiên bản checkout. Setup lưu lựa chọn client đã xác minh để dùng lại. Khi chưa có bản dựng sẵn đã rà soát, bootstrap từ mã nguồn dùng bản Rust đã ghim và tải [trình cài Rustup đã ghim](../../registry/bootstrap.json) nếu thiếu Rust. Cài Visual Studio 2022 C++ Build Tools và Windows SDK qua nhà phát hành khi cần. Công cụ đòi phê duyệt installer riêng hoặc giấy phép vẫn cần chủ sở hữu xử lý.

## Phân giải và cấp phát

Chạy `cnl tools resolve --repository <checkout>` để xem phiên bản, đường dẫn tệp thực thi và SHA-256 của từng công cụ. Manifest của kho mã cung cấp các điều kiện Cargo, Go, Node và CMake được hỗ trợ. Hồ sơ CIRNET dùng Git origin cục bộ chuẩn và định danh trong manifest, nên checkout đổi tên hoặc worktree liên kết vẫn dùng cùng hồ sơ. Toolchains từ chối định danh chuẩn xung đột và ghi riêng mã kho, đường dẫn và revision. Bản khóa còn ghi mã băm của manifest, thứ tự PATH và biến môi trường có phạm vi. Xem các bước bằng `cnl tools preview --repository <checkout> setup`, rồi truyền mã băm vào `cnl tools setup --repository <checkout> --preview-id <fingerprint>` để đưa vào hàng đợi. Tác vụ tiếp tục chạy sau khi đóng CLI. Dùng mã được trả về với `cnl tools job`, `logs` hoặc `cancel`.

Tác vụ đã dừng, bị gián đoạn hoặc thất bại vẫn giữ hồ sơ và nhật ký. Xem trước lại thao tác ban đầu với cùng thiết lập ngoại tuyến rồi truyền mã băm vào `cnl tools recover <id> --preview-id <fingerprint>`. Đồ thị phụ thuộc trong danh mục quyết định thứ tự cấp phát. Toolchains phát hiện vòng lặp và phụ thuộc không xác định trước khi thực thi. Điều kiện cần chủ sở hữu xử lý sẽ chặn bước cài phụ thuộc vào nó. Toolchains tái sử dụng công cụ tương thích hiện có. Tác vụ thành công lưu bản khóa JSON trong `environments`.

Danh mục đi kèm Windows x64 cấp phát Node.js kèm npm, Go, MinGit, PowerShell và CMake từ các gói portable đã ghim của nhà phát hành. Manifest và yêu cầu của chủ kho xác định phiên bản tương thích. Toolchains kiểm tra thành phần Rust, tệp MSVC và SDK, cùng bộ Qt MSVC x64 cần cho hồ sơ Dashboard. Bộ nhớ đệm lấy SHA-256 đã rà soát làm tên tệp. Cấp phát portable ngoại tuyến cần dữ liệu đã xác minh trong `cache`. Toolchains chuẩn bị và xác minh tệp thực thi trước khi công bố bản cài mới. Biên nhận lưu mã băm của gói và danh tính tệp thực thi. Các bản Node được quản lý còn ràng buộc wrapper, entry point CLI và metadata của npm. Bằng chứng phân giải npm ghi mã băm của entry point JavaScript. Cập nhật và sửa chữa giữ lại các bản cài trước.

Đặt `existing_root` trong `config.json` hoặc đặt `CIRNET_TOOLCHAINS_EXISTING_ROOT` trước khi khởi động dịch vụ. Đặt `managed_root` hoặc `CIRNET_TOOLCHAINS_MANAGED_ROOT` để chọn thư mục quản lý riêng đã tồn tại. Setup có thể bổ sung các thiết lập này vào cấu hình hiện có và giữ các trường khác. Dừng dịch vụ trước khi đổi thư mục lưu trữ. Bảng `executables` tùy chọn chứa đường dẫn tuyệt đối của công cụ theo mã. Bảng `packages` tùy chọn ghi đè các mục đi kèm cho mỗi công cụ được khai báo theo [định dạng manifest](../../registry/windows-x64.json). Mục đã rà soát có thể dùng `official_installer` với gói HTTPS và đối số cố định, `winget` với mã gói và phiên bản chính xác, `cargo_source` với đường dẫn mã nguồn tuyệt đối, mã băm `Cargo.lock` và đường dẫn tệp thực thi tương đối, hoặc `manual` với hướng dẫn. Ba loại đầu cần người vận hành dùng `--allow-installer` khi gửi bản xem trước đã rà soát. Cấu hình đường dẫn tệp thực thi cho bản cài bên ngoài khi cần. Thực hiện thao tác cần quyền nâng cao qua quy trình của nhà phát hành. Visual Studio, Windows SDK, Qt và bộ FPGA đã ghim là điều kiện do chủ sở hữu quản lý.

## Client công khai

Chạy `cirnet-toolchains request [--start]`, gửi một yêu cầu JSON UTF-8 vào stdin rồi đóng luồng vào. Client trả về một phản hồi JSON. Ví dụ `{"version":1,"request":{"action":"status"}}`. Phản hồi thành công chứa `version`, `ok` và `result`. Phản hồi lỗi chứa `version`, `ok` và đối tượng `error` với `code` và `message`. [Mã nguồn giao thức](../../src/protocol.rs) mô tả đầy đủ thao tác và trường dữ liệu. `resolve` nhận tùy chọn `revision` là mã commit Git đầy đủ viết thường để đọc dữ liệu đã commit từ kho đối tượng cục bộ. Bên gọi có thể đặt `verification: true` cho phép kiểm không cần build Dashboard của Testing. Các yêu cầu đang chạy có cùng kho, thao tác, mã băm, chế độ ngoại tuyến và quyền phê duyệt nhận cùng mã tác vụ.

Giao thức dùng Named Pipe cục bộ với độ dài khung 32 bit little-endian, JSON UTF-8 và giới hạn 1 MiB. Quyền truy cập Windows giới hạn điểm cuối cho người dùng chạy dịch vụ và từ chối máy khách từ xa. Dịch vụ chạy với quyền người dùng tiêu chuẩn và mặc định tự dừng sau 120 giây rảnh. Đặt `CIRNET_TOOLCHAINS_IDLE_SECONDS` trước khi khởi động để thay đổi thời gian chờ. Dịch vụ tuần tự hóa việc cài đặt và vẫn trả lời các yêu cầu về trạng thái, tiến độ và hủy trong khi tác vụ đang chạy.
