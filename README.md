# RustTaskManager

Диспетчер задач для Windows на Rust с нативным интерфейсом Win32.

- Процессы и сворачиваемые деревья, загрузка ЦП, память, диск, сеть и GPU.
- Графики производительности, службы и управление автозагрузкой.
- Установщик для Windows x64. В приложении есть переключатель «Настройки → Заменить Диспетчер задач Windows». Повторный запуск возвращает уже открытое окно.

Установщик доступен в [Releases](../../releases). Опция замены позволяет открывать RustTaskManager через Ctrl+Shift+Esc. Её можно выключить в настройках приложения. Удаление возвращает системный запуск Диспетчера задач.

Температура ЦП на поддерживаемых процессорах Intel требует отдельно установленного подписанного драйвера [PawnIO](https://pawnio.eu/). Пакет с модулем IntelMSR не устанавливает драйвер автоматически.

## Сборка

Нужны Rust с целевой платформой x86_64-pc-windows-msvc, MSVC и Windows SDK.

```powershell
cargo test --manifest-path shell/Cargo.toml --locked --release --bin RustTaskManager
cargo build --manifest-path shell/Cargo.toml --locked --release --bin RustTaskManager
```

Сборка установщика в Inno Setup 6.7.4. С модулем IntelMSR передайте ещё /DModuleDir с путём к каталогу, содержащему IntelMSR.bin и файлы лицензии из релиза.

```powershell
$exe = (Resolve-Path 'shell/target/release/RustTaskManager.exe').Path
$out = Join-Path (Get-Location) 'dist'
ISCC "/DSourceExe=$exe" "/O$out" installer/rust-task-manager.iss
```

Код распространяется под лицензией AGPL-3.0-only. Модуль IntelMSR распространяется отдельно под LGPL-2.1. Исходная разработка велась в локальной ветке [Arke](https://github.com/Koimsurai/Arke).
