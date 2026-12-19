# <img src="assets/stele.png" width="36" alt=""> Stele

Windows 10 / 11 x64 的便携系统工具。下载后直接运行，无需安装。

[下载 Stele.exe](https://github.com/ChatTMD/Stele/releases/latest/download/Stele.exe) · [官网](https://www.sonickit.top/stele) · [版本记录](https://github.com/ChatTMD/Stele/releases)

- **软件管理**　卸载程序，查找便携软件，统计安装目录、缓存和草稿大小。
- **磁盘分析**　用面积图查看大文件，点击「其余文件」按文件夹查找。盾牌表示系统目录。
- **自启动管理**　启用、禁用启动项，筛选并清理无效项。
- **系统设置**　管理 Windows 更新，查看和清理本机账户关联。

| 软件列表 | 全盘分析 |
| :---: | :---: |
| [![软件列表示例](assets/list.png)](assets/list.png) | [![全盘分析示例](assets/overview.png)](assets/overview.png) |
| **大文件夹** | **大文件** |
| [![大文件夹分析示例](assets/folders.png)](assets/folders.png) | [![大文件分析示例](assets/files.png)](assets/files.png) |

删除文件夹会包含图中未统计的内容，请核对完整路径。清理账户关联可能影响其他 Microsoft 服务，无法保证切换为本地账户或撤销网页登录。

## 从源码运行

安装 Rust 和 MSVC C++ 生成工具，执行 `powershell -File scripts/build.ps1 -Action Run`。将 `Run` 换成 `Test` 可运行测试，换成 `Package` 可生成 `dist/Stele.exe`。
