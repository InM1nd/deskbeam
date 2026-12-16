namespace DeskBeam;

/// <summary>Shared dark palette for dialogs.</summary>
internal static class Theme
{
    public static readonly Color Back = Color.FromArgb(0x1B, 0x1D, 0x23);
    public static readonly Color Surface = Color.FromArgb(0x26, 0x29, 0x31);
    public static readonly Color Border = Color.FromArgb(0x3A, 0x3E, 0x48);
    public static readonly Color Text = Color.FromArgb(0xE8, 0xEA, 0xEE);
    public static readonly Color Muted = Color.FromArgb(0x9A, 0xA0, 0xAC);
    public static readonly Color Accent = Color.FromArgb(0x22, 0xD3, 0xEE);   // cyan
    public static readonly Color Success = Color.FromArgb(0x34, 0xD3, 0x99);  // emerald
    public static readonly Color Error = Color.FromArgb(0xF8, 0x71, 0x71);

    public static Font UiFont() => new("Segoe UI", 9.75f);

    public static void ApplyForm(Form form)
    {
        form.BackColor = Back;
        form.ForeColor = Text;
        form.Font = UiFont();
        form.HandleCreated += (_, _) => Native.UseDarkTitleBar(form.Handle);
    }

    public static Button MakeButton(string text, bool primary = false)
    {
        var b = new Button
        {
            Text = text,
            AutoSize = true,
            AutoSizeMode = AutoSizeMode.GrowAndShrink,
            FlatStyle = FlatStyle.Flat,
            BackColor = primary ? Accent : Surface,
            ForeColor = primary ? Color.FromArgb(0x08, 0x2F, 0x36) : Text,
            Padding = new Padding(10, 3, 10, 3),
            Margin = new Padding(6, 3, 0, 3),
            UseVisualStyleBackColor = false,
            Cursor = Cursors.Hand,
        };
        b.FlatAppearance.BorderColor = primary ? Accent : Border;
        return b;
    }

    public static TextBox MakeTextBox(string placeholder = "") => new()
    {
        BackColor = Surface,
        ForeColor = Text,
        BorderStyle = BorderStyle.FixedSingle,
        PlaceholderText = placeholder,
        Dock = DockStyle.Fill,
        Margin = new Padding(0, 3, 0, 3),
    };

    public static Label MakeLabel(string text, bool muted = false) => new()
    {
        Text = text,
        AutoSize = true,
        ForeColor = muted ? Muted : Text,
        Margin = new Padding(0, 6, 0, 3),
    };

    public static ListBox MakeListBox() => new()
    {
        BackColor = Surface,
        ForeColor = Text,
        BorderStyle = BorderStyle.FixedSingle,
        Dock = DockStyle.Fill,
        IntegralHeight = false,
        Margin = new Padding(0, 3, 0, 3),
    };

    public static CheckBox MakeCheckBox(string text, bool isChecked) => new()
    {
        Text = text,
        Checked = isChecked,
        AutoSize = true,
        ForeColor = Text,
        Margin = new Padding(0, 4, 0, 4),
    };

    /// <summary>Logical (96-DPI) pixels → device pixels for this control's monitor.</summary>
    public static int Px(Control c, int logical) => (int)Math.Round(logical * c.DeviceDpi / 96.0);

    /// <summary>
    /// Single fixed-width column that grows vertically; the owning form uses AutoSize to wrap it.
    /// Children with Dock = Fill stretch to the column width.
    /// </summary>
    public static TableLayoutPanel Column(int width)
    {
        var panel = new TableLayoutPanel
        {
            ColumnCount = 1,
            AutoSize = true,
            AutoSizeMode = AutoSizeMode.GrowAndShrink,
            Padding = new Padding(16),
            Location = new Point(0, 0),
            BackColor = Back,
        };
        panel.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, width));
        return panel;
    }

    public static FlowLayoutPanel ButtonRow() => new()
    {
        FlowDirection = FlowDirection.RightToLeft,
        Dock = DockStyle.Fill,
        AutoSize = true,
        AutoSizeMode = AutoSizeMode.GrowAndShrink,
        WrapContents = false,
        Margin = new Padding(0, 10, 0, 0),
        BackColor = Back,
    };
}
