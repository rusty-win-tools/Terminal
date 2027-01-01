using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record ShellChoice(string Profile, string Name, string? Path);
    private sealed record Preferences(string Profile, int FontSize, int Scrollback, string Cursor, bool Blink);

    private readonly TextBox directory = new() { Header = "Starting folder", PlaceholderText = "Choose a local folder", MaxLength = 4096 };
    private readonly StackPanel profiles = new() { Spacing = 12 };
    private readonly Button backToTabs = new() { Content = "Back to terminals", Visibility = Visibility.Collapsed };
    private readonly TextBlock tabCount = RustyUi.Cell("0 / 8 tabs", true, true);
    private Button? cloneTab;
    private readonly ComboBox defaultProfile = new() { Header = "Default shell", HorizontalAlignment = HorizontalAlignment.Stretch };
    private readonly ComboBox cursor = new()
    {
        Header = "Cursor shape", ItemsSource = new[] { "Bar", "Block", "Underline" },
        HorizontalAlignment = HorizontalAlignment.Stretch
    };
    private readonly NumberBox fontSize = new()
    {
        Header = "Text size (12–26)", Minimum = 12, Maximum = 26, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline
    };
    private readonly NumberBox scrollback = new()
    {
        Header = "Scrollback lines", Minimum = 500, Maximum = 5000, SmallChange = 500, LargeChange = 1000,
        SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline
    };
    private readonly CheckBox blink = new() { Content = "Blink the cursor" };
    private readonly TextBlock sample = new() { Text = "Aa  Zz  0123456789  →", TextWrapping = TextWrapping.Wrap };
    private readonly TextBlock sampleCursor = new();
    private readonly TextBlock preferencesState = Hint("");
    private readonly FontFamily mono = new("Consolas");
    private ShellChoice[] choices = [];
    private Preferences saved = new("Cmd", 16, 2000, "Bar", true);
    private Preferences? recovering;
    private Task? initialLoad;
    private string home = "";
    private bool loadingPreferences, changingPreferences, launching, closingTab, choosingFolder;

    private void BuildPages()
    {
        CanClosePreviewAsync = ConfirmExitAsync;
        ReceivePathsAsync = UseFolderAsync;
        backToTabs.Click += (_, _) => GoTo(1);
        AddPage("New tab", "\uE710", Launcher(), InitializeAsync,
            RustyUi.Toolbar(backToTabs, ActionButton("Refresh shells", RefreshProfilesAsync)));
        cloneTab = ActionButton("New like this", CloneAsync);
        cloneTab.Visibility = Visibility.Collapsed;
        ToolTipService.SetToolTip(cloneTab, "Open a separate session with the same shell and starting folder");
        AddPage("Terminals", "\uE756", Workspace(), EnterWorkspaceAsync, RustyUi.Toolbar(
            cloneTab, ActionButton("New tab", () => { GoTo(0); return Task.CompletedTask; }, true)));
        AddPage("Preferences", "\uE713", OptionsPage(), InitializeAsync, ActionButton("Save preferences", SavePreferencesAsync, true));
        AddPage("Shortcuts", "\uE765", ShortcutPage(), commands: ActionButton("Terminals", () => { GoTo(1); return Task.CompletedTask; }));
        AddAccelerator(VirtualKey.N, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift, () => GoTo(0));
        AddAccelerator(VirtualKey.T, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift, async () => await GuardAsync(LaunchDefaultAsync));
        AddAccelerator(VirtualKey.W, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift, async () =>
        {
            if (hostIndex == 1 && active != null) await GuardAsync(() => CloseTabAsync(active));
        });
        AddAccelerator(VirtualKey.F, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift, OpenSearch);
        AddAccelerator(VirtualKey.A, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift, async () =>
        {
            if (!AcceptingInput) return;
            await GuardAsync(() => ViewAsync("all"));
            FocusGrid();
        });
        AddAccelerator(VirtualKey.Tab, VirtualKeyModifiers.Control, () => SwitchTab(1));
        AddAccelerator(VirtualKey.Tab, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift, () => SwitchTab(-1));
        AddAccelerator((VirtualKey)188, VirtualKeyModifiers.Control, () => GoTo(2));
        Root.PreviewKeyDown += (_, args) =>
        {
            if (hostDialog || hostCheckingClose || hostClosing || reviewingPaste) return;
            int code = (int)args.Key;
            if (AcceptingInput && Held(VirtualKey.Control) && !Held(VirtualKey.Menu) && code is 187 or 107 or 189 or 109 or 48)
            {
                args.Handled = true;
                ResizeFont(code == 48 ? 0 : code is 187 or 107 ? 1 : -1);
                return;
            }
            if (args.KeyStatus.WasKeyDown && Held(VirtualKey.Control) && Held(VirtualKey.Shift)
                && args.Key is VirtualKey.T or VirtualKey.W) args.Handled = true;
            if (args.Key == VirtualKey.Escape && hostIndex != 1 && active != null)
            {
                args.Handled = true;
                GoTo(1);
            }
        };
    }

    private static StackPanel Stack(params UIElement[] items)
    {
        var panel = new StackPanel { Spacing = 12 };
        foreach (var item in items) panel.Children.Add(item);
        return panel;
    }

    private static ScrollViewer Scroll(UIElement content) => new()
    {
        Content = content, VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
        HorizontalScrollMode = ScrollMode.Disabled, Padding = new(0, 0, 10, 8)
    };

    private static TextBlock Hint(string text)
    {
        var note = Caption(text);
        note.TextTrimming = TextTrimming.None;
        note.TextWrapping = TextWrapping.Wrap;
        return note;
    }

    private static TextBlock Section(string text)
    {
        var title = Heading(text);
        title.TextWrapping = TextWrapping.Wrap;
        title.TextTrimming = TextTrimming.None;
        return title;
    }

    private FrameworkElement Launcher()
    {
        var browse = ActionButton("Browse…", async () =>
        {
            if (await OpenFolderAsync() is string path) await UseFolderAsync([path]);
        });
        var reset = ActionButton("Home", () => { directory.Text = home; return Task.CompletedTask; });
        directory.IsSpellCheckEnabled = directory.IsTextPredictionEnabled = false;
        var folderTools = RustyUi.Toolbar(browse, reset);
        folderTools.VerticalAlignment = VerticalAlignment.Bottom;
        var folder = RustyUi.Cells((directory, 1), (folderTools, 1));
        folder.ColumnDefinitions[1].Width = GridLength.Auto;
        var panel = Stack(Card(Stack(folder, Hint("Applies to new tabs only. Drop one local folder to set it without running anything."))),
            Row(Section("Choose a shell"), new Grid(), tabCount), profiles,
            RustyUi.Inset(RustyUi.Pair(
                Stack(Section("Before you start"), Hint("Shells run with your Windows permissions, not in a sandbox. Use only trusted programs and folders. Closing a live tab also stops processes it started.")),
                Stack(Section("Local history"), Hint("Terminal does not save folders, keystrokes or output. Shells and the programs you use may keep their own records. No shell starts automatically.")), 600)));
        PageSurface.AllowDrop = true;
        PageSurface.DragOver += (_, args) =>
        {
            if (!launching && !hostDialog && !choosingFolder && args.DataView.Contains(StandardDataFormats.StorageItems))
                args.AcceptedOperation = DataPackageOperation.Copy;
        };
        PageSurface.Drop += async (_, args) =>
        {
            if (!args.DataView.Contains(StandardDataFormats.StorageItems)) return;
            args.Handled = true;
            await GuardAsync(async () =>
            {
                var deferral = args.GetDeferral();
                string[] paths;
                try { paths = (await args.DataView.GetStorageItemsAsync()).Select(item => item.Path).ToArray(); }
                finally { deferral.Complete(); }
                await UseFolderAsync(paths);
            });
        };
        return Scroll(panel);
    }

    private async Task UseFolderAsync(string[] paths)
    {
        if (choosingFolder || reviewingPaste || closingTab || launching || hostDialog || hostCheckingClose)
            throw new InvalidOperationException("Finish the current action first.");
        choosingFolder = true;
        try
        {
            await InitializeAsync();
            string before = directory.Text;
            string path = (await CallAsync(new { op = "reviewFolder", paths })).ToString();
            if (before.Length != 0 && before != home && !string.Equals(before, path, StringComparison.OrdinalIgnoreCase) &&
                !await ConfirmAsync("Change the starting folder?", $"Use {path} for future tabs instead of {before}? Running terminals stay unchanged.", "Use folder"))
                return;
            if (directory.Text != before) throw new InvalidOperationException("The starting folder changed. Review the selection again.");
            directory.Text = path;
            GoTo(0);
            Notify("Starting folder set for new tabs. No shell was opened.");
        }
        finally { choosingFolder = false; }
    }

    private async Task InitializeAsync()
    {
        initialLoad ??= LoadTerminalAsync();
        try { await initialLoad; }
        catch
        {
            initialLoad = null;
            profiles.Children.Clear();
            profiles.Children.Add(RustyUi.Empty("\uE7BA", "Couldn’t load shells",
                "Select Refresh shells to try again. No shell was started."));
            throw;
        }
    }

    private async Task LoadTerminalAsync()
    {
        profiles.Children.Clear();
        profiles.Children.Add(new ProgressBar { IsIndeterminate = true });
        var data = await CallAsync(new { op = "init" });
        var settings = data.GetProperty("settings");
        saved = new(settings.GetProperty("profile").ToString(), settings.GetProperty("font_size").GetInt32(),
            settings.GetProperty("scrollback").GetInt32(), settings.GetProperty("cursor").ToString(),
            settings.GetProperty("blink").GetBoolean());
        home = data.GetProperty("home").ToString();
        if (directory.Text.Length == 0) directory.Text = home;
        SetProfiles(data.GetProperty("shells"));
        ApplySettings(recovering ?? saved);
        recovering = null;
        if (data.GetProperty("protected").GetBoolean())
            Notify("Preferences are unreadable and protected. Using defaults.", InfoBarSeverity.Warning);
    }

    private void SetProfiles(JsonElement programs)
    {
        string profile = EditedSettings().Profile;
        choices = programs.EnumerateArray().Select(item => new ShellChoice(item.GetProperty("profile").ToString(),
            item.GetProperty("name").ToString(), item.GetProperty("path").GetString())).ToArray();
        loadingPreferences = true;
        defaultProfile.ItemsSource = choices.Select(p => new ComboBoxItem
        {
            Content = p.Name + (p.Path == null ? "  ·  Unavailable" : ""),
            IsEnabled = p.Path != null
        }).ToArray();
        defaultProfile.SelectedIndex = Array.FindIndex(choices, p => p.Profile == profile);
        loadingPreferences = false;
        DisplayProfiles();
    }

    private void DisplayProfiles()
    {
        backToTabs.Visibility = ShowIf(tabs.Count > 0);
        tabCount.Text = $"{tabs.Count} / 8 tabs  ·  {tabs.Count(t => t.Live)} active";
        tabPicker.Visibility = ShowIf(tabs.Count > 1);
        tabStrip.IsAddTabButtonVisible = tabs.Count < 8;
        profiles.Children.Clear();
        var programs = new List<Border>();
        foreach (var choice in choices)
        {
            bool preferred = choice.Profile == saved.Profile;
            var title = RustyUi.Toolbar(Section(choice.Name));
            if (preferred) title.Children.Add(RustyUi.Badge("Default"));
            FrameworkElement command;
            if (choice.Path == null) command = RustyUi.Badge("Unavailable");
            else if (tabs.Count == 8) command = Hint("Close a tab first");
            else
            {
                var launch = ActionButton("Open tab", () => LaunchAsync(choice.Profile, directory.Text.Trim()), preferred);
                launch.HorizontalAlignment = HorizontalAlignment.Stretch;
                AutomationProperties.SetName(launch, $"Open {choice.Name} tab");
                ToolTipService.SetToolTip(launch, choice.Path);
                command = launch;
            }
            string info = choice.Profile switch
            {
                "Cmd" => "AutoRun disabled",
                "Pwsh" => "No profile  ·  Update checks disabled",
                _ => "No profile"
            };
            if (preferred) info += "  ·  Ctrl+Shift+T";
            var description = Hint(choice.Path == null
                ? "Not found on a supported local drive. Refresh after installing." : $"{info}\n{choice.Path}");
            description.IsTextSelectionEnabled = true;
            var layout = new Grid { RowSpacing = 10 };
            layout.RowDefinitions.Add(new() { Height = GridLength.Auto });
            layout.RowDefinitions.Add(new());
            layout.RowDefinitions.Add(new() { Height = GridLength.Auto });
            Grid.SetRow(description, 1);
            Grid.SetRow(command, 2);
            layout.Children.Add(title);
            layout.Children.Add(description);
            layout.Children.Add(command);
            programs.Add(Card(layout));
        }
        profiles.Children.Add(RustyUi.Tiles(programs, 224, 3));
    }

    private async Task RefreshProfilesAsync()
    {
        await InitializeAsync();
        SetProfiles(await CallAsync(new { op = "profiles" }));
    }

    private FrameworkElement OptionsPage()
    {
        defaultProfile.SelectionChanged += (_, _) => PreferencesChanged();
        cursor.SelectionChanged += (_, _) => PreferencesChanged();
        fontSize.ValueChanged += (_, _) => PreferencesChanged();
        scrollback.ValueChanged += (_, _) => PreferencesChanged();
        blink.Click += (_, _) => PreferencesChanged();
        sample.FontFamily = sampleCursor.FontFamily = mono;
        blink.VerticalAlignment = VerticalAlignment.Bottom;
        var startup = Card(Stack(Section("New terminals"), defaultProfile, RustyUi.Pair(scrollback, cursor, 356),
            Hint("Save to use this shell, scrollback (500–5,000 lines) and cursor shape in new tabs. The starting folder is never saved.")));
        var display = Card(Stack(Section("Display"), RustyUi.Pair(fontSize, blink, 350),
            RustyUi.Inset(RustyUi.Toolbar(sample, sampleCursor)), Hint("Text size and blinking apply immediately.")));
        var reset = RustyUi.Toolbar(ActionButton("Use saved settings", () => { ApplySettings(saved); return Task.CompletedTask; }),
            ActionButton("Restore defaults", () => { ApplySettings(new("Cmd", 16, 2000, "Bar", true)); return Task.CompletedTask; }));
        preferencesState.VerticalAlignment = VerticalAlignment.Center;
        return Scroll(Stack(RustyUi.Pair(startup, display, 704), RustyUi.Pair(preferencesState, reset, 650),
            RustyUi.Inset(Stack(Section("Local storage"),
                Hint("Only preferences, appearance and explicitly saved Worksets are stored. Shell output and Find text stay in memory. The programs you run may keep their own history."),
                ActionButton("Keyboard and mouse shortcuts", () => { GoTo(3); return Task.CompletedTask; })))));
    }

    private ScrollViewer ShortcutPage()
    {
        Border Group(string title, params (string Keys, string Action)[] bindings)
        {
            var group = Stack(Section(title));
            foreach (var (keys, action) in bindings)
            {
                var binding = new TextBlock
                {
                    Text = keys, FontFamily = mono, FontSize = 13, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true
                };
                group.Children.Add(RustyUi.Cells((binding, 1), (Hint(action), 1.4)));
            }
            return Card(group);
        }
        var workspace = Group("Workspace",
                ("Ctrl+Shift+T", "Open a new tab with the saved default shell"),
                ("Ctrl+Shift+N", "Choose a shell and a starting folder"),
                ("Ctrl+Tab / Ctrl+Shift+Tab", "Switch to the next / previous tab"),
                ("Ctrl+Shift+W", "Close the active tab, confirming first for a live shell"),
                ("Ctrl+, / Ctrl+B", "Open Preferences / toggle the sidebar"),
                ("Ctrl+1 / 2 / 3 / 4", "New tab / Terminals / Preferences / Shortcuts"),
                ("Ctrl+Alt+J", "Worksets and offline guide"),
                ("Escape", "Return to your active tab from another page"));
        var scroll = Group("Find and scrollback",
                ("Ctrl+Shift+F", "Find literal text. An uppercase letter makes it case-sensitive."),
                ("Enter / Shift+Enter", "Next / previous match. Escape closes Find."),
                ("Wheel / Shift+Page Up or Down", "Scroll by lines / a page"),
                ("Shift+Home / Shift+End", "Oldest retained output / return to the bottom"),
                ("Ctrl+Plus / Ctrl+Minus / Ctrl+0", "Increase / decrease / reset text size. Ctrl+wheel also adjusts it."));
        var clipboard = Group("Selection and clipboard",
                ("Drag / Alt+drag", "Select text / a rectangle. Drag past the edges to scroll."),
                ("Double-click / triple-click", "Select a word / logical line"),
                ("Ctrl+Shift+A", "Select all retained output"),
                ("Ctrl+Shift+C / Ctrl+Insert", "Copy the selection"),
                ("Ctrl+C", "Copy the selection or interrupt the foreground command"),
                ("Ctrl+V / Ctrl+Shift+V / Shift+Insert", "Review clipboard text as one line before pasting"),
                ("Compose text / right-click the grid", "Use an input method editor and review the completed line before sending it"));
        return Scroll(Stack(
            Hint("Click the terminal grid to type. Tab, arrows, editing keys and F1–F12 go to the focused shell. App shortcuts take precedence."),
            RustyUi.Pair(workspace, clipboard, 790), scroll,
            Hint("Pastes are limited to 32 KiB. Controls, line breaks and directional marks are replaced with spaces. Enter is never appended.")));
    }

    private Preferences EditedSettings() => new(
        defaultProfile.SelectedIndex >= 0 && defaultProfile.SelectedIndex < choices.Length
            ? choices[defaultProfile.SelectedIndex].Profile : saved.Profile,
        double.IsFinite(fontSize.Value) ? (int)fontSize.Value : saved.FontSize,
        double.IsFinite(scrollback.Value) ? (int)scrollback.Value : saved.Scrollback,
        cursor.SelectedItem?.ToString() ?? saved.Cursor, blink.IsChecked == true);

    private void ApplySettings(Preferences settings)
    {
        loadingPreferences = true;
        defaultProfile.SelectedIndex = Array.FindIndex(choices, p => p.Profile == settings.Profile);
        cursor.SelectedItem = settings.Cursor;
        scrollback.Value = settings.Scrollback;
        fontSize.Value = settings.FontSize;
        blink.IsChecked = settings.Blink;
        loadingPreferences = false;
        PreferencesChanged();
    }

    private bool ValidNumbers => double.IsFinite(fontSize.Value) && double.IsFinite(scrollback.Value) &&
        fontSize.Value == Math.Truncate(fontSize.Value) && scrollback.Value == Math.Truncate(scrollback.Value);

    private void PreferencesChanged()
    {
        if (loadingPreferences) return;
        var current = EditedSettings();
        preferencesState.Text = !ValidNumbers ? "Enter whole numbers for text size and scrollback." :
            current == saved ? "No unsaved changes." : "Unsaved changes. Save preferences to keep them.";
        sample.FontSize = sampleCursor.FontSize = current.FontSize;
        sampleCursor.Text = current.Cursor switch { "Block" => "█", "Underline" => "▁", _ => "│" };
        AutomationProperties.SetName(sampleCursor, $"Cursor sample: {current.Cursor}");
        UpdateMetrics(current.FontSize);
        blinkTimer.Stop();
        caret.Opacity = sampleCursor.Opacity = 1;
        if (current.Blink) blinkTimer.Start();
    }

    private async Task SavePreferencesAsync()
    {
        await InitializeAsync();
        if (!ValidNumbers)
            throw new InvalidDataException("Enter whole numbers for text size and scrollback.");
        var value = EditedSettings();
        if (value.Profile != saved.Profile && !choices.Any(p => p.Profile == value.Profile && p.Path != null))
            throw new InvalidDataException("Choose an installed default shell.");
        changingPreferences = true;
        try
        {
            await CallAsync(new { op = "preferences", settings = new
            {
                profile = value.Profile, font_size = value.FontSize, scrollback = value.Scrollback,
                cursor = value.Cursor, blink = value.Blink
            } });
            saved = value;
            PreferencesChanged();
            DisplayProfiles();
            Notify("Preferences saved locally.", InfoBarSeverity.Success);
        }
        finally { changingPreferences = false; }
    }

    private async Task<bool> ConfirmExitAsync()
    {
        if (launching || closingTab || changingPreferences || reviewingPaste || choosingFolder) return false;
        int count = tabs.Count(t => t.Live);
        bool dirty = recovering != null || initialLoad?.IsCompletedSuccessfully == true && (!ValidNumbers || EditedSettings() != saved);
        if (count == 0 && !dirty) return true;
        string detail = (count == 0 ? "" : $"This stops {count} active shells and the processes they started. All scrollback will be lost. Save your work first. ") +
            (dirty ? "Unsaved preferences will be discarded." : "");
        if (!dirty || recovering != null)
            return await ConfirmAsync("Close Terminal?", detail, count > 0 ? "Stop and close" : "Discard and close");
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme, Title = "Close Terminal?",
            Content = (count > 0 ? $"Closing stops {count} running shells and their child processes. Save your work first. " : "") +
                "Save preference changes first? Terminal output and search terms are not saved.",
            PrimaryButtonText = "Save and exit", SecondaryButtonText = "Discard and exit",
            CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
        };
        ContentDialogResult decision;
        hostDialog = true;
        try { decision = await dialog.ShowAsync(); }
        finally { hostDialog = false; }
        if (decision == ContentDialogResult.None) return false;
        if (decision == ContentDialogResult.Secondary) return true;
        await SavePreferencesAsync();
        return ValidNumbers && EditedSettings() == saved;
    }
}
