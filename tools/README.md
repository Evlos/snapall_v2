# 端到端取证脚本

这些脚本跨进程驱动 `snapall_v2.exe`，证明它的行为，而不是证明它的代码长什么样。
原版 C++ 程序有一套同样的脚本（`E:\snapall\tools`），这里是移植过来的版本。

| 脚本 | 证明什么 |
| --- | --- |
| `e2e_hotkey.py` | 托盘实例起来了；按 `Print Screen` 真的写出一张 **活动窗口**的截图（尺寸等于那个窗口的 DWM 可见边框，且**不等于**虚拟桌面大小）；截图落在被截窗口的进程目录里；托盘菜单的「整屏截图」仍然可达（尺寸正好等于虚拟桌面） |
| `e2e_settings.py` | 托盘 →「设置…」能打开；每个控件都在；控件里的值就是注册表里的值；**录制快捷键真的录上了**（按钮文字变了，`RegionVk` 变成 0x78）；确定后写回注册表；取消后什么都没变；程序还活着 |
| `crash_events.ps1` | 读 Windows Application 日志里属于本程序的崩溃记录 |

## 运行

```powershell
# 先构建
powershell -NoProfile -ExecutionPolicy Bypass -File .\build.ps1

# 跑热键那条
python tools\e2e_hotkey.py --exe target\release\snapall_v2.exe

# 跑设置那条
python tools\e2e_settings.py --exe target\release\snapall_v2.exe

# 查崩溃
powershell -NoProfile -ExecutionPolicy Bypass -File tools\crash_events.ps1
```

退出码 0 表示全部通过，1 表示至少有一条没过。每一行都是 `PASS` / `FAIL` + 期望值与实测值。

## 需要什么

* **一个交互式桌面**：脚本要真的按键、真的抓屏。锁屏或断开远程桌面时不能跑。
* **Python 3**（只用标准库：`ctypes` / `winreg` / `glob`）。
* **程序不能已经在跑**：它是单实例的，已经有一个实例会把热键吃掉，整条测试就没有意义了
  —— 所以脚本一开始会先杀掉同名进程。
* **提权**：程序默认每次启动都请求管理员权限，脚本会把注册表里的 `Elevate` 临时改成 0，
  跑完再还原，免得每个脚本都弹一次 UAC。

## 注意

* 脚本会读写 `HKCU\Software\SnapAll`（`Elevate`、`RegionVk`、`RegionMods`、`JpegQuality`、
  `MarkColor`、`SaveRoot`）：**跑完会还原成原值**。
* 截图会真的写到保存目录（`<保存目录>\<进程名>\*.jpg`）。
* 脚本用 `WM_COMMAND` 直接给托盘线程发消息来触发菜单项（菜单和热键走的是同一个分发点），
  这跟用户点菜单走的是同一条路径。
