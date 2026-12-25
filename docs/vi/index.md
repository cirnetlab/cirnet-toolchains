# CIRNET Toolchains

[English](../en/index.md) · [README](../../README.md)

## Nền tảng vận hành chính thức

Windows x64 và Ubuntu 26.04 LTS x64 là hai nền tảng được nghiệm thu chính thức để vận hành.

Bootstrap Linux vẫn chấp nhận Ubuntu 24.04 LTS x64 để duy trì khả năng tương thích. Khả năng vận hành trên Ubuntu 24.04 chưa được xác minh.

## Ứng viên macOS ARM64

Nếu GitHub xác nhận không có runner `macos-26` ARM64 nhận job do thiếu công suất, một workflow riêng có thể chạy lại đúng job đó. Giới hạn là ba lần chạy, tính cả lần chạy lại thủ công. Hệ thống không thử lại nếu đã có bước bắt đầu, kiểm thử lỗi, job khác lỗi hoặc thiếu bằng chứng về nguyên nhân hủy. Khi hết lượt, workflow báo `BLOCKED` và CI native vẫn thất bại.

Bootstrap trên macOS dùng Perl của hệ thống để băm đường dẫn đã sắp xếp, số byte và nội dung đã chuẩn hóa CRLF giống bước build Rust. Nếu client dựng sẵn không khớp, quá trình kích hoạt sẽ dừng. Đối chiếu mã băm nguồn trong thông báo với `cirnet-toolchains --identity` và dùng bản dựng từ đúng checkout đã chọn.

Trên Apple Silicon, dùng shell ARM64 native và chạy `bash ./setup.sh --auto`. Build từ mã nguồn cần Apple Clang từ Xcode hoặc Xcode Command Line Tools. Toolchains dùng `xcrun` để tìm công cụ phát triển của Apple. Danh mục macOS ghim các gói Node.js, Go, CMake và Rustup. Công cụ ngoài danh mục cần bản cài tương thích hoặc nguồn cấp phát đã rà soát.

Thư mục trạng thái mặc định là `~/Library/Application Support/CIRNETLAB/Toolchains/macos-arm64`. Dùng `CIRNET_TOOLCHAINS_ROOT` để chọn vị trí khác. Công cụ kiểm thử nằm trong `.cirnet-toolchains/macos-arm64` của kho đã chọn. Dịch vụ xác thực UID của tiến trình kết nối Unix socket và kiểm tra tệp thực thi qua PID do hệ điều hành cung cấp. Darwin giám sát tiến trình theo nhóm và gửi tín hiệu kết thúc khi quá thời gian, bị hủy hoặc dịch vụ gián đoạn. Tiến trình con của nhà cung cấp trên macOS phải ở trong nhóm được cấp.

Job `macos-26` chạy trên máy và shell ARM64 native, không cài đặt bằng quyền quản trị và không cần checkout CIRNET Testing. Job kiểm tra bootstrap, IPC, thiết lập workspace, sửa chữa, cập nhật, tái sử dụng offline, khôi phục và thực thi managed với CLI đã ghim. **Cross-Platform CI Verified** yêu cầu CI và gói phát hành của cả ba nền tảng đều đạt cho cùng các revision ứng viên. Nghiệm thu vận hành là quyết định riêng. Nghiệm thu Windows trên VM và macOS trong môi trường thực tế được hoãn.

## Thiết lập workspace tự động

Chạy lệnh từ checkout Toolchains bằng tài khoản người dùng tiêu chuẩn.

```powershell
.\Setup.ps1 -Auto
.\Setup.ps1 -Auto -PreviewOnly -Offline
```

```bash
bash ./setup.sh --auto
bash ./setup.sh --auto --preview --offline
```

Setup ưu tiên đường dẫn workspace chỉ định trực tiếp hoặc `CIRNET_WORKSPACE_ROOT`, sau đó dùng lựa chọn đã lưu, tìm trong thư mục gần checkout hoặc thư mục hiện tại, rồi mới hỏi người dùng. Toolchains xác minh Git origin và ranh giới worktree của từng checkout. Dịch vụ dùng cùng môi trường để phân giải bản xem trước tương tác và kiểm tra kế hoạch được gửi. Nếu workspace thay đổi trước khi gửi, hãy xem và xác nhận lại kế hoạch. Để chạy không tương tác, lấy kế hoạch của dịch vụ bằng cách chạy Auto không có đầu vào tương tác, rồi truyền mã băm đã duyệt bằng `-PreviewId` hoặc `--preview-id`. Giữ nguyên danh sách kho mã và chế độ ngoại tuyến. `-PreviewOnly` hoặc `--preview` vẫn xem trước cục bộ ở chế độ chỉ đọc mà không khởi động dịch vụ.

Checkout tự phát hiện mà chưa khai báo hoặc không suy ra được yêu cầu công cụ sẽ được báo là chưa cấu hình và không nhận tác vụ. Auto có thể cấp phát cho các checkout đã cấu hình và báo rõ những checkout bị bỏ qua. Checkout được chỉ định trực tiếp vẫn cần có manifest hoặc dữ liệu build được hỗ trợ. Manifest sai, yêu cầu xung đột hoặc định danh kho mã không hợp lệ vẫn chặn trạng thái sẵn sàng. Chỉ khai báo đối tượng `tools` rỗng nếu kho mã thực sự không cần công cụ.

Trên Windows với bố cục mặc định, cả bootstrap và dịch vụ lưu gói phát triển mới tại `%LOCALAPPDATA%\CIRNETLAB\DevelopmentTools\.cirnet-toolchains`. Client, nhật ký tác vụ và khóa môi trường ở trong `Toolchains`; gói và cache kiểm thử dùng `tools-environment\.cirnet-toolchains` đã chọn. Đường dẫn chỉ định và cấu hình lưu sẵn được ưu tiên. Toolchains vẫn dùng lại được gói đã xác minh và bộ Rustup trong kho trạng thái cũ.

Bản xem trước workspace, setup từng kho và phân giải managed đọc cùng nguồn manifest. Toolchains nhận diện module được hỗ trợ sâu tối đa ba thư mục dưới `apps`, `crates`, `desktop`, `management`, `modules`, `native`, `packages`, `testing` và `tools`. Fixture, đầu ra build, thư mục phụ thuộc và checkout lồng riêng biệt được loại trừ. Xác minh tại một commit đọc blob từ Git. Toolchains gộp yêu cầu tương thích và báo phiên bản ghim xung đột. ESLint, Vitest và Playwright dùng lockfile npm đã rà soát của module khai báo chúng. Nếu nhiều module khai báo cùng công cụ kiểm thử, chọn riêng module tương ứng để giữ cách ly lockfile.

Sau khi thực thi, `tools workspace-jobs --preview-id HASH` trả các bộ đếm tổng hợp từ kết quả mới nhất của từng kho. Dùng mã tác vụ để xem công cụ còn thiếu và khóa môi trường. Auto hiển thị phiên bản và đường dẫn tệp thực thi đã chọn. Workspace có checkout chưa cấu hình, chưa được hỗ trợ, bị chặn hoặc thất bại sẽ không báo sẵn sàng đầy đủ dù các tác vụ khác đã thành công.

Khi mọi checkout đã cấu hình được cấp phát thành công và chỉ còn checkout tự phát hiện chưa cấu hình, Auto trả mã thoát 0. Kết quả ghi `provisioning_succeeded: true` và `ready: false`. Lỗi khám phá, yêu cầu chưa được hỗ trợ và tác vụ thất bại hoặc chưa hoàn tất vẫn trả mã thoát khác 0.

Toolchains kiểm tra ràng buộc phiên bản Node và npm, ghép công cụ đi kèm với bộ cài tương thích và báo thiếu công cụ khi chưa phân giải được phụ thuộc bắt buộc. Biên nhận của gói được quản lý phải có thông tin nguồn gốc hợp lệ. Nếu danh mục có artifact cho phiên bản đó, nhà cung cấp và checksum trong biên nhận phải khớp. Tác vụ Verify kiểm tra môi trường cuối vẫn khớp với định danh tệp thực thi và yêu cầu đã duyệt.

Auto chờ tối đa 45 phút cho mỗi tác vụ. Khi hết thời gian chờ, dùng `cnl tools job ID` để kiểm tra. Lỗi ghi journal chuyển các tác vụ bị ảnh hưởng sang trạng thái gián đoạn và chặn tác vụ mới cho đến khi quyền truy cập được khôi phục và dịch vụ khởi động lại. Dùng bản xem trước mới để phục hồi tác vụ. Lỗi journal không được báo là cấp phát thành công.

Trên Windows, tác vụ build từ mã nguồn Cargo đã duyệt dùng bộ công cụ MSVC được chọn và truyền đường dẫn build dạng ổ đĩa cục bộ thông thường cho Cargo. Dịch vụ quản lý tiến trình provider và các tiến trình con trong Windows Job Object, đồng thời báo riêng các trường hợp bị hủy, quá thời gian hoặc vượt giới hạn đầu ra.

Setup, Repair và Update đối chiếu định danh tệp thực thi cuối cùng với kế hoạch đã duyệt. Gói được duyệt có thể thay tệp thực thi đã chọn, và công cụ đi kèm tương thích có thể theo bộ cài cha đã duyệt. Provider build từ mã nguồn Cargo tạo bản sao nguồn riêng và lưu mã băm của bản sao, lockfile, môi trường build đã phân giải và tệp thực thi đầu ra. Biên nhận cũ thiếu bằng chứng vẫn được giữ trên đĩa và cần duyệt sửa trước khi dùng lại qua Toolchains.

Trên Windows, Toolchains dùng `vswhere` để tìm Visual Studio 2022 và 2026 rồi kiểm tra từ bản mới nhất đến cũ nhất để chọn bộ MSVC x64 đầy đủ, đúng phiên bản yêu cầu. Trình biên dịch và trình liên kết phải thuộc cùng một bộ công cụ. Toolchains cũng dùng `vswhere` để tìm các bản LLVM x64 của Visual Studio. Clang, clang-tidy và llvm-cov phải thuộc cùng bộ cài tương thích, kể cả số bản dựng. Bộ cài thiếu công cụ không đáp ứng được profile cần công cụ đó. Các lệnh kiểm tra metadata và phiên bản chạy trong Windows Job Object với giới hạn thời gian và đầu ra.

Để dùng lại bản build từ nguồn Cargo, biên nhận phải khớp phiên bản và đường dẫn tệp thực thi đã cấu hình, bản chụp mã nguồn hiện tại và `Cargo.lock` đã duyệt. Nếu kế hoạch cần cài hoặc sửa Rust trước khi build công cụ từ nguồn Cargo, Toolchains hoàn tất các bước đủ điều kiện và để bước build chờ xử lý. Duyệt bản xem trước mới cho riêng repo đó sau khi Rust sẵn sàng. Các tác vụ workspace đã thành công không cần gửi lại.

Setup, Repair và Update có thể bổ sung thành phần LLVM từ gói tương thích trong danh mục có phiên bản bằng hoặc mới hơn, tính cả số bản dựng. Toolchains bỏ qua gói có phiên bản thấp hơn và báo các thành phần vẫn còn thiếu.

Trên Ubuntu, setup lưu client, trạng thái dịch vụ và công cụ phát triển trong `${XDG_DATA_HOME:-$HOME/.local/share}/cirnetlab/toolchains/linux-x64`. Chọn `tools-environment` hiện có qua `--testing-root` hoặc `CIRNET_TOOLCHAINS_TESTING_ROOT`. Setup có thể dùng đường dẫn đã lưu, thư mục liền kề hoặc đề xuất thư mục mặc định trong lần chạy đầu ở terminal. Artifact kiểm thử Linux nằm trong `.cirnet-toolchains/linux-x64` của thư mục đó. Windows tiếp tục dùng LocalAppData và bố cục kho kiểm thử hiện có. Khi di chuyển kho được giữ lại, chỉ định vị trí trên nền tảng tương ứng.

Trên Ubuntu, Toolchains dùng lại bản cài Git, Python và Qt tương thích. Danh mục cũng có mã nguồn Git đã ghim, bản CPython có pip của Astral có thể di chuyển, và Qt Online Installer của Qt Company cho bộ Qt Linux x64. Build Git từ mã nguồn đã duyệt cần make, trình biên dịch C và các thư viện phát triển curl, OpenSSL, zlib và expat của Ubuntu. Qt cần thư viện đồ họa của hệ thống và có thể cần phiên tài khoản Qt. Duyệt riêng build từ mã nguồn hoặc trình cài có giấy phép bằng kế hoạch của kho mã với `cnl tools setup --preview-id HASH --allow-installer`. Chủ dự án quản lý việc cài gói cần đặc quyền. Chế độ ngoại tuyến có thể dùng archive Git đã xác minh trong cache hoặc bộ Qt tương thích hiện có. Bootstrap từ mã nguồn cần trình biên dịch gốc. Dùng `--prebuilt FILE --sha256 HASH` với tệp thực thi đã rà soát hoặc artifact HTTPS tương ứng.

Khi kho đã lưu không còn truy cập được, setup tự động tìm thư mục `tools-environment` liền kề có hồ sơ ghi đúng vị trí trước đó. Chỉ định đường dẫn hoặc chọn trong terminal để dùng vị trí khác. Dùng `-TestingRoot`, `--testing-root` hoặc các tùy chọn tương ứng cho kho phát triển, kho quản lý và kho cũ. Rà soát mã băm mới sau khi đổi kho. Bản xem trước chỉ đọc báo kho không truy cập được và giữ nguyên cấu hình. Toolchains dùng lại các bản cài có tệp thực thi và receipt vẫn xác minh được.

Cả hai script bootstrap xác minh tệp thực thi và giao thức của dịch vụ mới trước khi lưu lựa chọn client. Hàng đợi còn tác vụ sẽ hoãn thay thế. Trên Linux, provider, lệnh đọc metadata và lệnh dò phiên bản dùng chung cơ chế giám sát. Khi tác vụ bị hủy, hết thời gian chờ hoặc mất kênh điều khiển từ dịch vụ, tiến trình giám sát dừng và thu hồi toàn bộ cây tiến trình rồi mới nhả các khóa cài đặt đã kế thừa. Tổng stdout và stderr của provider bị giới hạn ở 1 MiB. Nếu vượt giới hạn, lệnh bị báo lỗi kể cả khi thoát thành công. Toolchains đọc từng blob Git đầu vào từ commit với kích thước tối đa 16 MiB. Lệnh đọc metadata Git và lệnh dò phiên bản vẫn áp dụng giới hạn đầu ra hiện có.

## Thiết lập Windows x64

Có thể bootstrap từ mã nguồn trong PowerShell thông thường. Setup tìm Visual Studio Build Tools và nạp môi trường trình biên dịch x64 cùng SDK cho bản build. Để chọn một bộ công cụ cụ thể đã cài, mở PowerShell từ x64 Native Tools Command Prompt của bộ đó rồi chạy Setup.

Chọn thư mục cục bộ thuộc quyền người dùng để lưu client, các bản cài, bộ nhớ đệm, nhật ký và trạng thái JSON. Thư mục trạng thái mặc định là `%LOCALAPPDATA%\CIRNETLAB\Toolchains`. Dùng `-ManagedRoot` để chọn một thư mục cục bộ có sẵn như `tools-environment` của nhóm và `-ExistingRoot` để tìm các tệp thực thi hiện có. Các bản cài mới và gói tải về nằm trong thư mục con `.cirnet-toolchains` của thư mục quản lý. Tác vụ, nhật ký và client vẫn nằm ở thư mục trạng thái. Toolchains vẫn có thể tái sử dụng các bản cài và bộ nhớ đệm đã xác minh ở thư mục trạng thái. Bootstrap có thể suy ra đường dẫn từ cách bố trí checkout CIRNET thông thường. Chủ sở hữu tiếp tục quản lý các checkout mã nguồn và thư mục cài đặt hiện có.

```powershell
$setup = .\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash -ExistingRoot $existingTools -ManagedRoot $existingTools
$env:CIRNET_TOOLCHAINS_EXE = $setup.executable
$env:CIRNET_TOOLCHAINS_ROOT = $setup.root
```

Tệp thực thi dựng sẵn có SHA-256 khớp giá trị đã rà soát chạy được khi máy chưa cài Rust hoặc CIRNET CLI. Để build từ mã nguồn, chạy `Setup.ps1` với MSVC Build Tools x64 và Windows SDK. Script tái sử dụng bản Rust ghim trong [rust-toolchain.toml](../../rust-toolchain.toml). Tệp dựng sẵn và rustup đều nhận tệp cục bộ hoặc URL HTTPS kèm SHA-256 đã rà soát độc lập. Trên máy mới, dùng bản dựng sẵn để khởi tạo dịch vụ hoặc truyền `-Rustup` và `-RustupSha256` để cấp phát bản Rust đã ghim và các thành phần bắt buộc. Build từ mã nguồn cần Visual Studio x64 C++ Build Tools và Windows SDK. Dùng trình cài đặt của nhà phát hành nếu hệ thống còn thiếu các điều kiện này. Bootstrap dùng thư mục riêng cho Rust và Cargo của bản cài đó, đồng thời giữ nguyên PATH toàn cục và thiết lập hồ sơ người dùng. Thêm `-Offline` để bootstrap từ mã nguồn khi đã có Rust tương thích và các phụ thuộc Cargo trong bộ nhớ đệm.

## Thiết lập một kho mã

Chạy `Setup.ps1 -Repository <checkout>` từ checkout Toolchains đã rà soát. Setup dùng lại lựa chọn đã lưu và tìm `tools-environment` cạnh nhóm checkout. Để chọn một thư mục hiện có trong lần đầu, truyền `-ManagedRoot`. Các gói được quản lý nằm trong `.cirnet-toolchains` của thư mục đó. Client, trạng thái dịch vụ và nhật ký tác vụ nằm trong thư mục trạng thái riêng của Toolchains. Truyền `-AdditionalTool node,git,pwsh` khi tác vụ cần các công cụ đó ngoài hồ sơ của kho mã. Setup trả mã tác vụ và trạng thái sẵn sàng cho từng kho.

Truyền bản dựng sẵn đã rà soát độc lập bằng `-Prebuilt`, `-PrebuiltSha256` và phiên bản qua `-PrebuiltVersion` nếu khác phiên bản checkout. Setup lưu SHA-256, định danh mã nguồn build và các khả năng giao thức của client đã xác minh. Client build từ mã nguồn khác cần nâng cấp rõ ràng kể cả khi cùng chuỗi phiên bản. Dùng `-SourceRevision` để yêu cầu client được đóng dấu đúng commit. Setup chỉ kích hoạt client thay thế khi dịch vụ chấp nhận thay lúc rảnh. Dùng `-BuildFromSource` để thay lựa chọn đó bằng bản build từ checkout đã rà soát. Khi chưa có bản dựng sẵn đã rà soát, bootstrap từ mã nguồn dùng bản Rust đã ghim và tải [trình cài Rustup đã ghim](../../registry/bootstrap.json) nếu thiếu Rust. Cài Visual Studio 2022 hoặc 2026 C++ Build Tools và Windows SDK qua nhà phát hành khi cần. Công cụ đòi phê duyệt installer riêng hoặc giấy phép vẫn cần chủ sở hữu xử lý.

## Workspace dùng chung và khôi phục

```powershell
.\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash
$workspace = 'E:\ALL_PROJECTS\LUAN_VAN_TOT_NGHIEP\REPO'
$preview = .\Setup.ps1 -Workspace -WorkspaceRoot $workspace -PreviewOnly
$preview
.\Setup.ps1 -Workspace -WorkspaceRoot $workspace -PreviewId $preview.fingerprint
```

Bước khám phá xác minh Git origin cục bộ và ranh giới worktree, nhận diện checkout đổi tên và worktree liên kết, rồi báo lý do bỏ qua checkout. Bản xem trước đọc metadata mà không chạy script dự án. Rà soát yêu cầu, trở ngại của từng repo và các phiên bản đã được nhóm trước khi chạy Setup với cùng lựa chọn và chế độ ngoại tuyến. Dịch vụ từ chối fingerprint đã cũ và lưu một tác vụ cho mỗi repo hợp lệ. Tác vụ có yêu cầu tương thích dùng lại bản cài đã xác minh. Phiên bản ghim và npm lockfile khác nhau giữ lựa chọn riêng.

Thêm `cirnet-toolchain.json` để khai báo yêu cầu bổ sung từ danh mục. Schema 1 nhận bảng `tools` với các ràng buộc số `exact` và `minimum`. Ràng buộc khai báo thu hẹp yêu cầu native. Cần sửa khi phiên bản ghim xung đột, công cụ không có trong danh mục hoặc trình quản lý gói chưa được hỗ trợ. Bảng `tools` rỗng xác nhận checkout không cần công cụ khi không suy ra yêu cầu nào.

```json
{"schema":1,"tools":{"cmake":{"minimum":"3.30"},"node":{"exact":"26.12.1"},"git":{}}}
```

Dùng `cnl tools job`, `logs`, `cancel` và `recover` với mã tác vụ trả về. Bước cài và giấy phép cần phê duyệt vẫn chờ được rà soát và gửi riêng. Giao thức phiên bản 1 hỗ trợ `workspace_submit` với cùng root, danh sách repo và chế độ ngoại tuyến như `workspace`, cùng fingerprint đã duyệt trong trường `preview`. Phản hồi chứa số liệu tóm tắt và mã tác vụ. Gọi `workspace_jobs` với fingerprint và con trỏ `after` tùy chọn để tìm các tác vụ đã lưu khi kết nối lại. Yêu cầu `workspace` nhận đối tượng `page` gồm `section`, `offset` và `fingerprint`. Bản xem trước lớn mặc định trả trang repo đầu tiên. Dùng `next_offset` với cùng fingerprint và chọn `repositories`, `skipped` hoặc `tool_groups` để xem chi tiết.

Công cụ khai báo tường minh thay giá trị mặc định cũ của chính công cụ đó. Ràng buộc native vẫn áp dụng. Checkout dùng `pnpm-lock.yaml` hoặc `yarn.lock` nhận chẩn đoán trình quản lý gói chưa được hỗ trợ. Cần giải quyết xung đột giữa metadata npm và lockfile của trình quản lý khác trước khi cấp phát.

Khởi tạo client tương thích trước. Bản xem trước dùng client và kho đã lưu mà không khởi chạy dịch vụ hay ghi cấu hình. Nếu thiếu Git, chạy riêng `Setup.ps1 -Repository <directory> -AdditionalTool git` hoặc cấu hình tệp Git đã cài. Thêm `-Repository` để giới hạn phạm vi và dùng `-Offline` ở cả hai lệnh để dùng tài nguyên cache đã xác minh. Đặt `-TestingRoot` khi khởi tạo để dùng lại `tools-environment` đã giữ. Dùng `-DevelopmentRoot` để chọn kho phát triển khác.

| Nhóm | Cách quản lý |
| --- | --- |
| Phát triển | Git, PowerShell, CMake, Go, Node/npm và Python/pip dạng portable. Rustup cấp phát bản Rust đúng phiên bản. Qt dùng Qt Online Installer và thành phần SDK MSVC x64 đã ghim. |
| Kiểm thử | LLVM, cargo-llvm-cov và cargo-audit trong kho kiểm thử. Clippy và thành phần LLVM của Rust đi cùng Rustup. Thiết lập workspace phát hiện ESLint, Vitest và Playwright được khai báo trong checkout có npm lockfile. Dùng `-AdditionalTool` để yêu cầu chúng cho riêng một repo. Gói npm được cô lập theo lockfile và Chromium được giữ trong kho kiểm thử. |
| Hệ thống | Phát hiện và xác minh Visual Studio 2022 hoặc 2026 C++ Build Tools và Windows SDK. Cài riêng bằng trình cài của nhà phát hành. |

Với dự án thiếu manifest được hỗ trợ, chạy `Setup.ps1 -Repository <path> -AdditionalTool python,pip` rồi dùng `cnl tools exec --repository <path> --tool pip -- pip --version`. Để dùng tương tác, `-AddToUserPath` thêm thư mục công cụ Phát triển của một hồ sơ sẵn sàng vào PATH người dùng khi được yêu cầu rõ ràng. Lệnh managed vẫn dùng tệp thực thi đã phân giải.

Qt cần MSVC/SDK tương thích đã cài và phê duyệt của chủ sở hữu. Trước khi gửi bản xem trước Qt với `--allow-installer`, hãy rà soát điều khoản giấy phép Qt và bảo đảm trình cài của nhà phát hành dùng được tài khoản Qt. Cờ này cho phép chạy trình cài với chấp nhận giấy phép. Toolchains xác minh mã băm đã ghim và chữ ký nhà phát hành Qt, rồi chỉ yêu cầu thành phần SDK đã ghim. Bộ SDK tương thích đã cài được tái sử dụng.

## Phân giải và cấp phát

Chạy `cnl tools resolve --repository <checkout>` để xem phiên bản, đường dẫn tệp thực thi và SHA-256 của từng công cụ. Manifest của kho mã cung cấp các điều kiện Cargo, Go, Node và CMake được hỗ trợ. Hồ sơ CIRNET dùng Git origin cục bộ chuẩn và định danh trong manifest, nên checkout đổi tên hoặc worktree liên kết vẫn dùng cùng hồ sơ. Toolchains từ chối định danh chuẩn xung đột và ghi riêng mã kho, đường dẫn và revision. Bản khóa còn ghi mã băm của manifest, thứ tự PATH và biến môi trường có phạm vi. Xem các bước bằng `cnl tools preview --repository <checkout> setup`, rồi truyền mã băm vào `cnl tools setup --repository <checkout> --preview-id <fingerprint>` để đưa vào hàng đợi. Tác vụ tiếp tục chạy sau khi đóng CLI. Dùng mã được trả về với `cnl tools job`, `logs` hoặc `cancel`.

Tác vụ đã dừng, bị gián đoạn hoặc thất bại vẫn giữ hồ sơ và nhật ký. Xem trước lại thao tác ban đầu với cùng thiết lập ngoại tuyến rồi truyền mã băm vào `cnl tools recover <id> --preview-id <fingerprint>`. Đồ thị phụ thuộc trong danh mục quyết định thứ tự cấp phát. Toolchains phát hiện vòng lặp và phụ thuộc không xác định trước khi thực thi. Điều kiện cần chủ sở hữu xử lý sẽ chặn bước cài phụ thuộc vào nó. Toolchains tái sử dụng công cụ tương thích hiện có. Tác vụ thành công lưu bản khóa JSON trong `environments`. Repair xác minh biên nhận, tái sử dụng bản cài còn nguyên vẹn và chuẩn bị bản thay thế trước khi công bố. npm có thể sửa từ cache ngoại tuyến đã kiểm tra toàn vẹn. Chromium bị thiếu hoặc hỏng cần sửa trực tuyến khi không có bản thay thế đã xác minh. Cache cũ chỉ ghi mã băm của tệp thực thi cần làm mới trực tuyến một lần để ghi đầy đủ cây tệp Chromium và headless shell. Các bản cài cũ vẫn ở vị trí hiện tại.

Danh mục đi kèm Windows x64 cấp phát Node.js kèm npm, Go, MinGit, PowerShell và CMake từ các gói portable đã ghim của nhà phát hành. Manifest và yêu cầu của chủ kho xác định phiên bản tương thích. Toolchains kiểm tra thành phần Rust, tệp MSVC và SDK, cùng bộ Qt MSVC x64 cần cho hồ sơ Dashboard. Bộ nhớ đệm lấy SHA-256 đã rà soát làm tên tệp. Cấp phát portable ngoại tuyến cần dữ liệu đã xác minh trong `cache`. Toolchains chuẩn bị và xác minh tệp thực thi trước khi công bố bản cài mới. Biên nhận lưu mã băm của gói và danh tính tệp thực thi. Các bản Node được quản lý còn ràng buộc wrapper, entry point CLI và metadata của npm. Bằng chứng phân giải npm ghi mã băm của entry point JavaScript. Cập nhật và sửa chữa giữ lại các bản cài trước.

Đặt `existing_root` trong `config.json` hoặc đặt `CIRNET_TOOLCHAINS_EXISTING_ROOT` trước khi khởi động dịch vụ. Đặt `managed_root` hoặc `CIRNET_TOOLCHAINS_MANAGED_ROOT` để chọn thư mục quản lý riêng đã tồn tại. Setup có thể bổ sung các thiết lập này vào cấu hình hiện có và giữ các trường khác. Dừng dịch vụ trước khi đổi thư mục lưu trữ. Bảng `executables` tùy chọn chứa đường dẫn tuyệt đối của công cụ theo mã. Bảng `packages` tùy chọn ghi đè các mục đi kèm cho mỗi công cụ được khai báo theo [định dạng manifest](../../registry/windows-x64.json). Mục đã rà soát có thể dùng `official_installer` với gói HTTPS và đối số cố định, `winget` với mã gói và phiên bản chính xác, `cargo_source` với đường dẫn mã nguồn tuyệt đối, mã băm `Cargo.lock` và đường dẫn tệp thực thi tương đối, hoặc `manual` với hướng dẫn. Ba loại đầu cần người vận hành dùng `--allow-installer` khi gửi bản xem trước đã rà soát. Khi chưa phê duyệt, các bước độc lập vẫn chạy và tác vụ trả trạng thái `blocked` cùng các việc chủ sở hữu cần xử lý và bản khóa môi trường một phần. Cấu hình đường dẫn tệp thực thi cho bản cài bên ngoài khi cần. Thực hiện thao tác cần quyền nâng cao qua quy trình của nhà phát hành. Visual Studio, Windows SDK và bộ FPGA đã ghim là điều kiện do chủ sở hữu quản lý. Qt cần phê duyệt trình cài và giấy phép riêng nếu chưa có bộ công cụ tương thích.

## Cấu trúc mã nguồn

Crate Rust đặt điểm khởi chạy chương trình tại `src/main.rs` và xuất API công khai qua `src/lib.rs`.

| Module | Trách nhiệm |
| --- | --- |
| [`client`](../../src/client/mod.rs) | Định danh client, khôi phục bootstrap và thiết lập workspace tương tác. |
| [`resolution`](../../src/resolution/mod.rs) | Khám phá kho mã, xác định yêu cầu công cụ, phân giải theo danh mục và nhận diện bộ công cụ Windows. |
| [`provisioning`](../../src/provisioning/mod.rs) | Lập kế hoạch cài đặt, xác minh gói, sửa chữa và giám sát tiến trình của nhà cung cấp. |
| [`service`](../../src/service/mod.rs) | Vòng đời tác vụ, giao thức và khung IPC, cùng cơ chế truyền tải theo nền tảng. |
| [`store.rs`](../../src/store.rs) | Đường dẫn lưu trữ dùng chung, đọc ghi trạng thái, mã kiểm tra toàn vẹn và giao diện chạy lệnh thăm dò có giới hạn. |

## Client công khai

Chạy `cirnet-toolchains request [--start]`, gửi một yêu cầu JSON UTF-8 vào stdin rồi đóng luồng vào. Client trả về một phản hồi JSON. Ví dụ `{"version":1,"request":{"action":"status"}}`. Phản hồi thành công chứa `version`, `ok` và `result`. Phản hồi lỗi chứa `version`, `ok` và đối tượng `error` với `code` và `message`. [Mã nguồn giao thức](../../src/service/protocol.rs) mô tả đầy đủ thao tác và trường dữ liệu. `resolve` nhận tùy chọn `revision` là mã commit Git đầy đủ viết thường để đọc dữ liệu đã commit từ kho đối tượng cục bộ. Bên gọi có thể đặt `verification: true` cho phép kiểm không cần build Dashboard của Testing. `resolve` và `profile` của `preview` và `submit` nhận cùng các trường `revision`, `verification` và `additional_tools`. Tác vụ giữ hồ sơ để phục hồi bằng mã băm của bản xem trước mới. Các yêu cầu đang chạy có cùng kho, thao tác, mã băm, chế độ ngoại tuyến và quyền phê duyệt nhận cùng mã tác vụ.

Windows dùng Named Pipe cục bộ giới hạn cho người dùng chạy dịch vụ. Ubuntu dùng Unix socket trong thư mục riêng của chủ sở hữu và xác minh UID của tiến trình ở cả hai đầu. Giao thức dùng độ dài khung 32 bit little-endian, JSON UTF-8 và giới hạn 1 MiB. Dịch vụ chạy với quyền người dùng tiêu chuẩn và mặc định tự dừng sau 120 giây rảnh. Đặt `CIRNET_TOOLCHAINS_IDLE_SECONDS` trước khi khởi động để thay đổi thời gian chờ. Dịch vụ tuần tự hóa việc cài đặt và vẫn trả lời các yêu cầu về trạng thái, tiến độ và hủy trong khi tác vụ đang chạy. Trạng thái ghi phiên bản dịch vụ, phiên bản giao thức, tệp thực thi và SHA-256. Client so sánh mã băm của mình với tệp thực thi của tiến trình dịch vụ đã xác thực. Yêu cầu có `--start` chỉ thay bản build khác khi dịch vụ xác nhận đã hết tác vụ hoạt động. Yêu cầu thiếu `--start` có thể xem tình trạng khác bản build.

## CI native và gói phát hành

[Workflow Native CI](../../.github/workflows/native-ci.yml) chạy khi có pull request vào `master`, push lên `master` hoặc khởi chạy thủ công. Workflow dùng runner GitHub-hosted `windows-2025` (x64 với MSVC và Windows SDK) và `ubuntu-26.04` (Ubuntu 26.04 LTS x64, tài khoản thường, tiến trình không có capability hiệu lực). Mỗi job kiểm tra máy chạy và Rust target trước khi xác minh.

Runner Windows tạo một tài khoản thường tạm thời trong nhóm Users cục bộ. Trước khi tải dependencies, CI thử chạy tác vụ với Task Scheduler ở chế độ S4U và mức Limited. Nếu tác vụ vẫn ở trạng thái `Ready` với mã `0x00041303` (chưa từng chạy), CI ghi lại các sự kiện Scheduler có sẵn và xóa tác vụ. Chỉ khi không có đầu ra của tiến trình con và không có dấu hiệu tác vụ đã chạy, CI mới thử đăng nhập cục bộ một lần bằng cùng tài khoản qua `Start-Process -Credential`. CI tạo mật khẩu mới trong bộ nhớ. Cả hai cách đều không lưu mật khẩu trong workflow.

Cả hai cách đều yêu cầu đúng SID, token PowerShell x64 không có quyền quản trị (batch với S4U, interactive khi đăng nhập cục bộ), thư mục nguồn chỉ đọc, vùng lưu trữ riêng có quyền ghi và mã thoát `73`. Preflight dừng nếu tiến trình con thất bại hoặc Windows báo từ chối đăng nhập. CI dùng phương thức đã xác minh để chạy kiểm thử offline một lần với Cargo, Rustup, profile và workspace riêng. Bước xác minh yêu cầu mã thoát `0`. Bước dọn dẹp xóa tác vụ, tài khoản và profile Windows nếu có.

Nếu không cấp được image Ubuntu yêu cầu, gate Linux bị chặn cho đến khi có runner tạm thời native Ubuntu 26.04 LTS x64 với Bash, Git, PowerShell, Python, Rustup và trình biên dịch C hệ thống.

Mỗi job kiểm tra định dạng, chạy Clippy với lockfile và từ chối warning, chạy bộ test Rust và build release với lockfile. Smoke test dùng vùng lưu trữ cô lập, từ chối checksum bootstrap sai và giao thức không tương thích, thử gửi workspace offline và từ chối bản duyệt cũ, chạy Setup, Repair, Update, Verify và phục hồi job gián đoạn từ journal. Workflow build CIRNET CLI tại revision đã ghim và chạy bài Rust managed của CIRNET Testing tại revision đã ghim trên cùng client release. Gói chẩn đoán lưu log lệnh và kết quả từng bước. Điều kiện máy chạy không đạt được ghi là `BLOCKED`, còn bước chưa chạy được ghi là `NOT_RUN`.

Mỗi job đạt trên `master` tải lên một gói phát hành riêng theo target. Gói chứa ZIP gồm chương trình và giấy phép, `verification.json` ghi revision của mã nguồn và các thành phần tích hợp, môi trường, SHA-256 của chương trình và kết quả xác minh, cùng `SHA256SUMS` cho ZIP và tệp metadata. Thứ tự, quyền và thời gian trong ZIP được cố định theo commit. Dựng lại từ revision đã ghi với bản Rust, lockfile, image runner và SDK tương ứng. Phạm vi tái lập chỉ áp dụng với cùng môi trường biên dịch đã ghi. Kiểm tra checksum bằng `sha256sum -c SHA256SUMS` trên Ubuntu hoặc `Get-FileHash -Algorithm SHA256` trên Windows trước khi dùng chương trình với checkout mã nguồn tương ứng.

Pull request chạy cùng bộ kiểm tra và tải lên gói chẩn đoán. Chỉ job đạt trên `master` mới lưu cache dùng chung và tải lên gói phát hành ứng viên. Để nghiệm thu vận hành, cả hai job CI native trên Windows x64 và Ubuntu 26.04 LTS x64 phải đạt cho cùng revision.
