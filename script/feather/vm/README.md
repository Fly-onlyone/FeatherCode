## Testing in a virtual machine

Unfinished builds of Feather IDE are installed and tested only in the Hyper-V guest, never on the host. A run restores the guest's checkpoint, so the guest must be off before it starts.

```
$env:FEATHER_VM_USER = '<guest account>'   # and FEATHER_VM_PASSWORD, unless the account has none
pwsh script\feather\vm\test-feather.ps1 -Installer target\FeatherCode-x86_64.exe
pwsh script\feather\vm\test-feather.ps1 -Installer target\FeatherCode-x86_64.exe -Gpu
```

The reports land in `target\vm-reports\<date>\` and `target\vm-reports\<date>-gpu\`, outside git; `cargo clean` deletes them. Start with `logs\results.json`, then read every picture in `screenshots\`.
