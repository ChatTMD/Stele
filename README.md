<p align="center">
  <img src="assets/stele.png" width="72" alt="Stele 图标">
</p>

<h1 align="center">Stele</h1>

<p align="center">
  <a href="https://github.com/ChatTMD/Stele/releases/download/v0.11/Stele.exe"><img src="https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD%E6%AD%A3%E5%BC%8F%E7%89%88%E6%9C%AC-v0.11-c45113" alt="下载正式版本 v0.11（Windows x64 EXE）" width="128" height="20"></a>
</p>

<p align="center">Stele 是一款 Windows 系统工具，可以分析磁盘占用、卸载软件和管理自启动项。</p>

<p align="center">
  <a href="assets/list.png"><img src="assets/list.png" width="48%" align="middle" alt="软件列表，显示发布者、大小和安装日期"></a>
  <a href="assets/overview.png"><img src="assets/overview.png" width="48%" align="middle" alt="全盘视图，显示各类占用和可用空间"></a>
</p>

<p align="center">
  <a href="assets/folders.png"><img src="assets/folders.png" width="48%" align="middle" alt="查看大文件夹的大小和路径"></a>
  <a href="assets/files.png"><img src="assets/files.png" width="48%" align="middle" alt="按大小查找视频、压缩包等大文件"></a>
</p>

- **软件管理**　查找已安装的程序和便携软件，查看安装目录、缓存和草稿占用，选择常规卸载或强制卸载。
- **磁盘分析**　在「详情」中选择磁盘。「全盘」按大小排列软件、文件夹和大文件，同时显示预留、未统计和可用空间。单独列出的文件不会重复计入文件夹。
- **回收站**　双击打开 Windows 回收站。右键选择「清空回收站」并确认，只清空当前磁盘的回收站。
- **自启动项**　启用或禁用开机启动项，筛选并清理无效项。
- **系统设置**　调整 Windows 更新的暂停时长，查看和清理本机账户关联。

**使用方法**　下载并运行 `Stele.exe`，无需安装。打开「软件卸载」，切换「列表」和「详情」查看软件与磁盘占用。

[查看发行版](https://github.com/ChatTMD/Stele/releases) · Windows 10 / 11 x64 · Rust · [官网](https://www.sonickit.top/stele)

截图使用示例数据。删除文件夹会一并删除图中未列出的内容，请核对完整路径。清空回收站后无法从中还原文件。

清理账户关联可能影响其他 Microsoft 服务，无法保证切换为本地账户或撤销网页登录。

<details>
<summary>从源码运行</summary>

安装 Rust 和 MSVC C++ 生成工具后，执行 `powershell -File scripts/build.ps1 -Action Run`。将 `Run` 换成 `Test` 可运行测试，换成 `Package` 可生成 `dist/Stele.exe`。

</details>
