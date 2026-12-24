# CIRNET Toolchains

`cirnet-toolchains` quản lý tập trung việc tải, cài đặt, kiểm tra phiên bản và cung cấp môi trường công cụ kỹ thuật dùng chung cho toàn bộ repository thuộc tổ chức CIRNETLAB.

Toolchains tự động phát hiện nhu cầu công cụ của workspace, tái sử dụng phiên bản tương thích và cung cấp môi trường riêng cho từng repository. Không cần cài thủ công từng công cụ được hỗ trợ.

## 1. Yêu cầu trước khi sử dụng

| Hệ điều hành | Điều kiện cần chuẩn bị |
| --- | --- |
| Windows x64 | Windows PowerShell 5.1 trở lên; Visual Studio 2022 C++ Build Tools (MSVC x64) và Windows SDK nếu build từ mã nguồn hoặc cần biên dịch C++. |
| Ubuntu 24.04 LTS x64 | Bash; trình biên dịch và các thư viện hệ thống cần thiết nếu build từ mã nguồn. Xem [hướng dẫn Linux](docs/vi/index.md#thiết-lập-workspace-tự-động). |

Chạy bằng tài khoản người dùng thông thường. Nếu có client dựng sẵn đã được xác minh độc lập bằng SHA-256, có thể bootstrap mà không cần cài Rust trước. Các điều kiện hệ thống phục vụ build dự án vẫn phải được đáp ứng.

Chuẩn bị các Git checkout của CIRNETLAB trong một thư mục chung. Ví dụ:

```text
CIRNETLAB/
├── REPO/
│   ├── cirnet-toolchains/
│   ├── cirnet-cli/
│   ├── cirnet-testing/
│   └── ... (các repository CIRNETLAB khác)
└── tools-environment/
```

Tên và vị trí thư mục có thể thay đổi. Toolchains xác minh Git origin và worktree thay vì chỉ dựa vào tên thư mục. Không tự clone repository.

## 2. Automatic Setup — thiết lập lần đầu

Mở terminal tại thư mục gốc của checkout `cirnet-toolchains`.

**Windows (PowerShell)**

```powershell
.\Setup.ps1 -Auto
```

**Ubuntu (Bash)**

```bash
bash ./setup.sh --auto
```

Toolchains sẽ:

1. Khởi tạo hoặc tái sử dụng client và dịch vụ nền.
2. Xác định workspace và vị trí lưu trữ công cụ, yêu cầu lựa chọn nếu cần.
3. Nhận diện các Git checkout của CIRNETLAB và tổng hợp yêu cầu từ manifest, lockfile được hỗ trợ và danh mục công cụ.
4. Hiển thị kế hoạch để người dùng xem xét và xác nhận.
5. Cấp phát các công cụ phù hợp, tái sử dụng gói đã xác minh và lưu trạng thái môi trường cho từng repository.

Các công cụ chưa có trong danh mục, yêu cầu không tương thích hoặc điều kiện hệ thống còn thiếu sẽ được thông báo thay vì tự động cài đặt tùy ý.

## 3. Công cụ được quản lý và vị trí lưu trữ

| Nhóm | Công cụ | Vị trí mặc định hoặc ưu tiên |
| --- | --- | --- |
| Development | Git, PowerShell, CMake, Rust/Rustup/Cargo, Go, Node.js/npm, Python/pip, Qt theo nhu cầu và danh mục của từng nền tảng | Kho phát triển cấp người dùng |
| Testing & Benchmark | ESLint, Vitest, Playwright/Chromium, LLVM, cargo-llvm-cov, cargo-audit | Kho kiểm thử trong `tools-environment/` |
| System Prerequisites | MSVC x64, Windows SDK và các gói hệ thống Linux cần thiết | Do người dùng cài đặt riêng; Toolchains nhận diện và kiểm tra |

Clippy và các thành phần LLVM của Rust do Rustup quản lý cùng toolchain Rust. Qt dùng lại SDK tương thích; nếu cần installer, phải xem xét giấy phép và phê duyệt riêng. Không phải mọi công cụ đều được cài trong mỗi lần setup.

- Windows: trạng thái/client tại `%LOCALAPPDATA%\CIRNETLAB\Toolchains`; kho phát triển mặc định tại `%LOCALAPPDATA%\CIRNETLAB\DevelopmentTools`.
- Ubuntu: client, trạng thái và kho phát triển dưới `${XDG_DATA_HOME:-$HOME/.local/share}/cirnetlab/toolchains/linux-x64`.
- Kho kiểm thử: thư mục `tools-environment` được chọn; công cụ nằm dưới `.cirnet-toolchains` (Linux có thư mục nền tảng `linux-x64`).

Toolchains ưu tiên đường dẫn chỉ định, cấu hình đã lưu, vị trí liền kề và lựa chọn của người dùng. Nếu cần chỉ định lại kho khi đổi máy hoặc di chuyển ổ đĩa, chạy:

**Windows — ví dụ workspace trên ổ E**

```powershell
.\Setup.ps1 -Auto -WorkspaceRoot "E:\ALL_PROJECTS\LUAN_VAN_TOT_NGHIEP\REPO" -TestingRoot "E:\ALL_PROJECTS\LUAN_VAN_TOT_NGHIEP\tools-environment"
```

**Ubuntu — ví dụ workspace trong thư mục người dùng**

```bash
bash ./setup.sh --auto --workspace-root "$HOME/CIRNETLAB/REPO" --testing-root "$HOME/CIRNETLAB/tools-environment"
```

Thay đường dẫn ví dụ bằng vị trí thực tế. Giữ lại kho cũ để tái sử dụng các gói và receipt còn hợp lệ. Không trộn công cụ Windows và Linux.

## 4. Quản lý bằng CIRNET CLI

Sau khi bootstrap thành công, sử dụng [CIRNET CLI](https://github.com/cirnetlab/cirnet-cli) (`cnl`) để quản lý hằng ngày. Nếu chưa có `cnl`, build theo [hướng dẫn CIRNET CLI](https://github.com/cirnetlab/cirnet-cli/blob/master/docs/en/commands.md) bằng môi trường Rust phù hợp, rồi gọi executable trực tiếp hoặc đưa vào PATH theo nhu cầu.

```text
cnl tools workspace --auto
```

Lệnh này thực hiện lại quy trình khám phá, xem trước, xác nhận và thiết lập môi trường workspace. Sử dụng khi thêm repository, thay đổi yêu cầu công cụ hoặc cần cập nhật môi trường.

| Lệnh | Chức năng |
| --- | --- |
| `cnl tools workspace` | Xem trước nhu cầu công cụ của workspace mà không cài đặt. |
| `cnl tools status` | Kiểm tra trạng thái dịch vụ nền. |
| `cnl tools inventory` | Xem danh sách công cụ được nhận diện. |
| `cnl tools storage` | Kiểm tra vị trí các kho lưu trữ. |
| `cnl tools diagnose` | Chẩn đoán client và môi trường. |
| `cnl tools jobs` | Xem danh sách tác vụ. |
| `cnl tools job <id>` | Xem trạng thái một tác vụ. |
| `cnl tools logs <id>` | Xem nhật ký tác vụ. |
| `cnl tools cancel <id>` | Yêu cầu hủy tác vụ. |

Có thể quản lý qua giao diện terminal bằng `cnl tui`, chọn **Tools & Environments**.

### Thiết lập và sử dụng môi trường của một repository

Thay `<checkout>` bằng đường dẫn checkout thực tế; thay `<fingerprint>` bằng mã trả về từ bước preview.

```text
cnl tools resolve --repository <checkout>
cnl tools preview --repository <checkout> setup
cnl tools setup --repository <checkout> --preview-id <fingerprint>
```

Nếu repository cần Rust, có thể chạy Cargo trong môi trường đã phân giải:

```text
cnl tools exec --repository <checkout> -- cargo --version
```

Các lệnh build và verify tương thích của CIRNET CLI hỗ trợ tùy chọn `--managed-tools`. Toolchains cung cấp môi trường; repository sở hữu quy trình build và kiểm thử. Không cần thêm tất cả công cụ vào PATH toàn cục.

## 5. Bổ sung nhu cầu công cụ cho repository

Toolchains đọc metadata dự án được hỗ trợ, chẳng hạn Cargo, Go, Node/npm và CMake. Khi cần yêu cầu bổ sung, tạo `cirnet-toolchain.json` tại thư mục gốc của repository:

```json
{
  "schema": 1,
  "tools": {
    "cmake": { "minimum": "3.30" },
    "git": {}
  }
}
```

Có thể khai báo phiên bản `exact` hoặc `minimum`. Công cụ phải tồn tại trong danh mục và có provider tương thích với nền tảng. Nếu chưa được hỗ trợ, cần bổ sung catalog/provider của Toolchains; không tự suy đoán nguồn tải.

## 6. Kiểm tra, sửa chữa và sử dụng ngoại tuyến

Sau khi đã khởi tạo client tương thích và có Git, có thể xem trước nhu cầu ngoại tuyến mà không thay đổi kho:

```text
cnl tools workspace --offline
```

Để thiết lập bằng các gói đã có, thực hiện `cnl tools workspace --auto --offline` và xác nhận kế hoạch. Nếu thiếu tài nguyên đã xác minh, Toolchains sẽ báo trở ngại.

Khi công cụ bị hỏng:

```text
cnl tools preview --repository <checkout> repair
cnl tools repair --repository <checkout> --preview-id <fingerprint>
```

Với tác vụ gián đoạn, xem lại nhật ký, tạo preview mới cho thao tác ban đầu với cùng tùy chọn, rồi chạy `cnl tools recover <id> --preview-id <fingerprint>`. Không sử dụng fingerprint cũ sau khi thay đổi cấu hình hay kho lưu trữ.

Nếu tác vụ báo `blocked`, kiểm tra điều kiện còn thiếu. Với installer hoặc giấy phép cần phê duyệt (ví dụ Qt), chỉ gửi kế hoạch đã xem xét với `--allow-installer` khi đã chấp thuận điều khoản và điều kiện cài đặt. Không bỏ qua kiểm tra tính toàn vẹn của gói.

Thông tin về bootstrap bằng client dựng sẵn, cấu hình nâng cao, protocol và các giới hạn nền tảng: [English guide](docs/en/index.md) · [Hướng dẫn tiếng Việt](docs/vi/index.md).

[English guide](docs/en/index.md) · [Hướng dẫn tiếng Việt](docs/vi/index.md) · [Changelog](CHANGELOG.md) · [Licensing](LICENSING.md)
