param(
    [string] $Exe,
    [string] $IconFile
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;

public static class SteleIcon {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr BeginUpdateResource(string path, bool deleteExisting);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool UpdateResource(IntPtr update, IntPtr type, IntPtr id, ushort language,
        byte[] data, uint size);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool EndUpdateResource(IntPtr update, bool discard);

    static readonly int[] Sizes = { 16, 20, 24, 32, 40, 48, 64, 128, 256 };

    static GraphicsPath RoundRect(float x, float y, float width, float height, float radius) {
        var path = new GraphicsPath();
        float diameter = 2 * radius;
        path.AddArc(x, y, diameter, diameter, 180, 90);
        path.AddArc(x + width - diameter, y, diameter, diameter, 270, 90);
        path.AddArc(x + width - diameter, y + height - diameter, diameter, diameter, 0, 90);
        path.AddArc(x, y + height - diameter, diameter, diameter, 90, 90);
        path.CloseFigure();
        return path;
    }

    static byte[] Render(int size) {
        using (var image = new Bitmap(size, size, PixelFormat.Format32bppArgb))
        using (var draw = Graphics.FromImage(image))
        using (var data = new MemoryStream()) {
            draw.SmoothingMode = SmoothingMode.AntiAlias;
            draw.PixelOffsetMode = PixelOffsetMode.HighQuality;
            draw.ScaleTransform(size / 96f, size / 96f);
            // One carved silhouette on transparency. The shoulder and the plinth
            // stay broad enough to read at the smallest shell sizes.
            using (var stone = new GraphicsPath())
            using (var face = new LinearGradientBrush(new Point(21, 0), new Point(59, 88),
                Color.FromArgb(248, 247, 243), Color.FromArgb(162, 169, 177)))
            using (var side = new LinearGradientBrush(new Point(59, -10), new Point(72, 100),
                Color.FromArgb(143, 150, 160), Color.FromArgb(70, 77, 88)))
            using (var cut = new SolidBrush(Color.FromArgb(70, 77, 88))) {
                stone.AddLine(18, 74, 20, 21);
                stone.AddBezier(20, 21, 20, 18, 21, 17, 24, 16);
                stone.AddBezier(24, 16, 35, 13, 35, 5, 47, 5);
                stone.AddBezier(47, 5, 60, 5, 61, 13, 72, 16);
                stone.AddBezier(72, 16, 75, 17, 76, 18, 76, 21);
                stone.AddLine(76, 21, 78, 74);
                stone.CloseFigure();
                draw.FillPath(side, stone);
                using (var front = new GraphicsPath()) {
                    front.AddLine(18, 74, 20, 21);
                    front.AddBezier(20, 21, 20, 18, 21, 17, 24, 16);
                    front.AddBezier(24, 16, 34, 13, 36, 5, 44, 5);
                    front.AddBezier(44, 5, 52, 5, 54, 13, 64, 16);
                    front.AddBezier(64, 16, 67, 17, 68, 18, 68, 21);
                    front.AddLine(68, 21, 70, 74);
                    front.CloseFigure();
                    draw.FillPath(face, front);
                }
                if (size >= 32) {
                    draw.FillPolygon(cut, new[] { new Point(44, 21), new Point(49, 26),
                        new Point(44, 31), new Point(39, 26) });
                    draw.FillRectangle(cut, 42, 36, 4, 24);
                    draw.FillRectangle(cut, 33, 36, 3, 15);
                    draw.FillRectangle(cut, 52, 36, 3, 15);
                } else {
                    draw.FillRectangle(cut, 40, 24, 7, 32);
                }
                using (var plinth = RoundRect(8, 79, 80, 12, 2))
                using (var baseFace = new LinearGradientBrush(new Point(8, 78), new Point(8, 92),
                    Color.FromArgb(202, 206, 209), Color.FromArgb(129, 137, 147))) {
                    draw.FillPath(baseFace, plinth);
                    draw.SetClip(plinth);
                    draw.FillRectangle(side, 79, 79, 10, 13);
                    draw.ResetClip();
                }
            }
            image.Save(data, ImageFormat.Png);
            return data.ToArray();
        }
    }

    public static void Write(string exe, string iconFile) {
        var images = new byte[Sizes.Length][];
        for (int i = 0; i < Sizes.Length; i++) images[i] = Render(Sizes[i]);
        if (!String.IsNullOrEmpty(iconFile)) {
            using (var file = File.Create(iconFile))
            using (var writer = new BinaryWriter(file)) {
                Header(writer);
                uint offset = (uint)(6 + Sizes.Length * 16);
                for (int i = 0; i < Sizes.Length; i++) {
                    Entry(writer, Sizes[i], images[i]);
                    writer.Write(offset);
                    offset += (uint)images[i].Length;
                }
                foreach (var image in images) writer.Write(image);
            }
        }
        if (String.IsNullOrEmpty(exe)) return;
        using (var group = new MemoryStream())
        using (var writer = new BinaryWriter(group)) {
            Header(writer);
            IntPtr resource = BeginUpdateResource(exe, false);
            if (resource == IntPtr.Zero) ThrowLastError();
            bool commit = false;
            try {
                for (int i = 0; i < Sizes.Length; i++) {
                    int id = 101 + i;
                    Entry(writer, Sizes[i], images[i]);
                    writer.Write((ushort)id);
                    if (!UpdateResource(resource, (IntPtr)3, (IntPtr)id, 0, images[i], (uint)images[i].Length))
                        ThrowLastError();
                }
                var descriptor = group.ToArray();
                if (!UpdateResource(resource, (IntPtr)14, (IntPtr)101, 0, descriptor, (uint)descriptor.Length))
                    ThrowLastError();
                commit = true;
            } finally {
                if (!EndUpdateResource(resource, !commit) && commit) ThrowLastError();
            }
        }
    }

    static void Header(BinaryWriter writer) {
        writer.Write((ushort)0);
        writer.Write((ushort)1);
        writer.Write((ushort)Sizes.Length);
    }

    static void Entry(BinaryWriter writer, int size, byte[] png) {
        writer.Write((byte)(size % 256));
        writer.Write((byte)(size % 256));
        writer.Write((byte)0);
        writer.Write((byte)0);
        writer.Write((ushort)1);
        writer.Write((ushort)32);
        writer.Write((uint)png.Length);
    }

    static void ThrowLastError() {
        throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
    }
}
'@
[SteleIcon]::Write($Exe, $IconFile)
