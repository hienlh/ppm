# Trên HIEN-PC, gõ `bash` trong PowerShell là WSL: gọi Git Bash bằng đường dẫn đầy đủ

- Chủ đề: công cụ
- Ngày: 2026-12-25
- Nguồn: plans/reports/261225-e50bd7be-role-handover.md §2; memory Claude project_powershell-bash-resolves-to-wsl
- Rà lại trước: 2027-03-25
- Trạng thái: đang đúng

Script `.sh` (publish, release) phải chạy bằng Git Bash qua đường dẫn đầy đủ của `bash.exe` của Git, không gọi `bash` trần trong PowerShell.
