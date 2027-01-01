using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed class TerminalTab(long id, string profile, string directory, TabViewItem item)
    {
        internal long Id { get; } = id;
        internal string Profile { get; } = profile;
        internal string Directory { get; } = directory;
        internal TabViewItem Item { get; } = item;
        internal bool Live { get; set; } = true;
        internal bool Running => Live && Status == "Running";
        internal string Status { get; set; } = "Starting…";
        internal string FindText { get; set; } = "";
        internal string AppliedFind { get; set; } = "";
        internal bool FindOpen { get; set; }
    }

    private readonly List<TerminalTab> tabs = [];
    private readonly TabView tabStrip = new()
    {
        IsAddTabButtonVisible = true, CanDragTabs = false, CanReorderTabs = false, TabWidthMode = TabViewWidthMode.SizeToContent, Height = 44
    };
    private readonly Grid terminalArea = new() { RowSpacing = 4 };
    private readonly Grid workspaceRoot = new();
    private readonly UserControl terminal = new()
    {
        IsTabStop = true, HorizontalContentAlignment = HorizontalAlignment.Stretch, VerticalContentAlignment = VerticalAlignment.Stretch
    };
    private readonly Canvas surface = new() { UseLayoutRounding = false };
    private readonly Border gridBorder = new() { CornerRadius = new(8), Padding = new(8), BorderThickness = new(1) };
    private readonly ScrollBar history = new() { Orientation = Orientation.Vertical, Width = 16, Minimum = 0 };
    private readonly TextBlock stateText = RustyUi.Cell("");
    private readonly TextBlock startText = Caption("");
    private readonly TextBlock dimensions = RustyUi.Cell("", true, true);
    private readonly TextBox find = new()
    {
        PlaceholderText = "Find literal text  ·  use uppercase to match case", MaxLength = 512,
        IsSpellCheckEnabled = false, IsTextPredictionEnabled = false
    };
    private readonly TextBlock match = RustyUi.Cell("", muted: true);
    private readonly Grid findBar = new() { Visibility = Visibility.Collapsed };
    private readonly DispatcherTimer findDelay = new() { Interval = TimeSpan.FromMilliseconds(155) };
    private readonly Button paste = IconButton("\uE77F", "Review clipboard text (Ctrl+Shift+V)");
    private readonly Button composeText = IconButton("\uE765", "Compose text using an input method editor");
    private readonly Button bottom = IconButton("\uE74B", "Return to the bottom (Shift+End)");
    private readonly Button tabPicker = IconButton("\uE70D", "Switch to an open tab");
    private readonly InfoBar tabError = new() { Severity = InfoBarSeverity.Error, IsClosable = false };
    private readonly DispatcherTimer updates = new() { Interval = TimeSpan.FromMilliseconds(40) };
    private readonly DispatcherTimer blinkTimer = new() { Interval = TimeSpan.FromMilliseconds(550) };
    private TerminalTab? active;
    private bool syncingTabs, polling, repaint, syncingHistory, restoringSearch;
    private (long Id, int Cols, int Rows, int Width, int Height) lastSize;

    private Grid Workspace()
    {
        tabStrip.AddTabButtonClick += async (_, _) => await GuardAsync(LaunchDefaultAsync);
        AutomationProperties.SetName(tabStrip, "Terminal tabs");
        tabPicker.Click += (_, _) => ChooseTab();
        tabError.Content = RustyUi.Toolbar(ActionButton("Retry in a new tab", CloneAsync), ActionButton("Choose shell or folder", async () =>
        {
            if (active is { Live: false } tab) await UseFolderAsync([tab.Directory]);
        }));
        tabStrip.TabCloseRequested += async (_, args) =>
        {
            var tab = tabs.FirstOrDefault(t => t.Item == args.Tab);
            if (tab != null) await GuardAsync(() => CloseTabAsync(tab));
        };
        tabStrip.SelectionChanged += (_, _) =>
        {
            if (syncingTabs || tabStrip.SelectedItem is not TabViewItem item) return;
            var tab = tabs.FirstOrDefault(t => t.Item == item);
            if (tab != null && tab != active) Activate(tab);
        };
        updates.Tick += async (_, _) =>
        {
            if (!polling && !hostClosing && !closingTab) await GuardAsync(PollAsync);
        };
        blinkTimer.Tick += (_, _) =>
        {
            if (active?.Live == true && hostIndex == 1 && terminal.FocusState != FocusState.Unfocused)
                caret.Opacity = caret.Opacity > 0 ? 0 : 1;
            else caret.Opacity = 1;
            if (hostIndex == 2) sampleCursor.Opacity = sampleCursor.Opacity > 0 ? 0 : 1;
        };
        history.Scroll += async (_, args) =>
        {
            if (active == null || syncingHistory || !AcceptingInput) return;
            int offset = (int)Math.Max(0, Math.Round(history.Maximum - args.NewValue));
            await GuardAsync(() => ViewAsync("offset", offset));
            if (args.ScrollEventType == ScrollEventType.EndScroll) FocusGrid();
        };
        AutomationProperties.SetName(history, "Terminal scrollback");
        AutomationProperties.SetName(find, "Find in terminal output");
        AutomationProperties.SetHelpText(find, "Use uppercase to match case. Enter finds the next match, Shift+Enter the previous match. Escape closes Find.");
        var earlier = IconButton("\uE70E", "Previous match");
        var later = IconButton("\uE70D", "Next match");
        var done = IconButton("\uE711", "Close Find");
        earlier.Click += async (_, _) => await GuardAsync(() => FindAsync(true));
        later.Click += async (_, _) => await GuardAsync(() => FindAsync(false));
        done.Click += async (_, _) => await GuardAsync(HideSearchAsync);
        find.TextChanged += (_, _) =>
        {
            if (active == null || restoringSearch || !active.FindOpen || active.FindText == find.Text) return;
            active.FindText = find.Text;
            match.Text = "Finding…";
            findDelay.Stop();
            findDelay.Start();
        };
        findDelay.Tick += async (_, _) =>
        {
            findDelay.Stop();
            if (AcceptingInput) await GuardAsync(() => FindAsync(true, true));
        };
        find.PreviewKeyDown += async (_, args) =>
        {
            if (args.Key == VirtualKey.Escape) { args.Handled = true; await GuardAsync(HideSearchAsync); }
            if (args.Key == VirtualKey.Enter)
            {
                args.Handled = true;
                await GuardAsync(() => FindAsync(Held(VirtualKey.Shift)));
            }
        };
        match.TextAlignment = TextAlignment.Center;
        var search = RustyUi.Cells((find, 1), (match, 1), (RustyUi.Toolbar(earlier, later, done), 1));
        search.ColumnDefinitions[1].Width = new(80);
        search.ColumnDefinitions[2].Width = GridLength.Auto;
        findBar.Children.Add(search);
        var findButton = IconButton("\uE721", "Find (Ctrl+Shift+F)");
        findButton.Click += (_, _) => OpenSearch();
        var all = IconButton("\uE8B3", "Select all retained text");
        all.Click += async (_, _) => { await GuardAsync(() => ViewAsync("all")); FocusGrid(); };
        var copy = IconButton("\uE8C8", "Copy selection");
        copy.Click += async (_, _) => await GuardAsync(() => CopyAsync(false));
        paste.Click += async (_, _) => await GuardAsync(PasteAsync);
        composeText.Click += async (_, _) => await GuardAsync(ComposeAsync);
        bottom.Click += async (_, _) => { await GuardAsync(() => ViewAsync("bottom")); FocusGrid(); };
        var more = IconButton("\uE712", "Selection, clipboard and compose actions");
        more.Flyout = GridMenu(includeFind: false);
        var tools = RustyUi.Toolbar(findButton, all, copy, paste, composeText, more, bottom);
        tools.VerticalAlignment = VerticalAlignment.Center;
        var heading = Row(tabPicker, tabStrip, tools);
        void FitCommands(double width)
        {
            bool compact = width < 740;
            all.Visibility = copy.Visibility = paste.Visibility = composeText.Visibility = ShowIf(!compact);
            more.Visibility = ShowIf(compact);
        }
        FitCommands(740);
        heading.SizeChanged += (_, e) => FitCommands(e.NewSize.Width);
        var viewport = new Grid { ColumnSpacing = 2 };
        viewport.ColumnDefinitions.Add(new());
        viewport.ColumnDefinitions.Add(new() { Width = GridLength.Auto });
        Grid.SetColumn(history, 1);
        surface.Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent);
        Root.ActualThemeChanged += (_, _) => InputFocusChanged();
        terminal.Content = surface;
        AttachInput();
        gridBorder.Child = terminal;
        gridBorder.Style = StyleFor("Card");
        viewport.Children.Add(gridBorder);
        viewport.Children.Add(history);
        var state = RustyUi.Inset(stateText);
        state.Padding = new(8, 2, 8, 2);
        stateText.FontSize = 12;
        startText.VerticalAlignment = VerticalAlignment.Center;
        var errorArea = new ScrollViewer { Content = tabError, MaxHeight = 164, HorizontalScrollMode = ScrollMode.Disabled };
        FrameworkElement[] rows = [heading, errorArea, findBar, viewport, Row(state, startText, dimensions)];
        for (int i = 0; i < rows.Length; i++)
        {
            terminalArea.RowDefinitions.Add(new() { Height = i == 3 ? new(1, GridUnitType.Star) : GridLength.Auto });
            Grid.SetRow(rows[i], i);
            terminalArea.Children.Add(rows[i]);
        }
        var empty = Scroll(Stack(RustyUi.Empty("\uE756", "No open terminals",
            "Choose a shell and a local starting folder. No shell runs until you open a tab."),
            ActionButton("Choose a shell", () => { GoTo(0); return Task.CompletedTask; }, true)));
        workspaceRoot.Children.Add(empty);
        workspaceRoot.Children.Add(terminalArea);
        terminalArea.Visibility = Visibility.Collapsed;
        return workspaceRoot;
    }

    private void ChooseTab()
    {
        if (!AcceptingInput || closingTab) return;
        var menu = new MenuFlyout();
        foreach (var tab in tabs)
        {
            var item = new MenuFlyoutItem { Text = $"{tab.Item.Header}  ·  {tab.Status}" };
            if (tab == active) item.Icon = new FontIcon { Glyph = "\uE73E" };
            AutomationProperties.SetName(item, $"{item.Text}. Start: {tab.Directory}");
            ToolTipService.SetToolTip(item, $"Start: {tab.Directory}");
            item.Click += (_, _) =>
            {
                if (tabs.Contains(tab)) Activate(tab);
            };
            menu.Items.Add(item);
        }
        menu.ShowAt(tabPicker);
    }

    private async Task EnterWorkspaceAsync()
    {
        await InitializeAsync();
        PresentWorkspace();
        if (active != null) await PollAsync();
    }

    private void PresentWorkspace()
    {
        workspaceRoot.Children[0].Visibility = ShowIf(active == null);
        terminalArea.Visibility = ShowIf(active != null);
        if (cloneTab != null) cloneTab.Visibility = ShowIf(active != null);
        if (active == null) return;
        repaint = true;
        if (hostIndex == 1) DispatcherQueue.TryEnqueue(() =>
        {
            if (hostIndex != 1 || hostDialog || active == null) return;
            if (active.FindOpen)
            {
                find.Focus(FocusState.Programmatic);
                if (active.AppliedFind != active.FindText) findDelay.Start();
            }
            else FocusGrid();
        });
    }

    private void FocusGrid()
    {
        if (AcceptingInput) terminal.Focus(FocusState.Programmatic);
    }

    private async Task LaunchDefaultAsync()
    {
        await InitializeAsync();
        await LaunchAsync(saved.Profile, directory.Text.Trim());
    }

    private Task CloneAsync()
    {
        if (active != null) return LaunchAsync(active.Profile, active.Directory);
        GoTo(0);
        return Task.CompletedTask;
    }

    private async Task LaunchAsync(string profile, string path)
    {
        if (launching || closingTab || hostDialog || hostCheckingClose || choosingFolder || reviewingPaste) return;
        if (tabs.Count >= 8) { Notify("Close a tab first. Up to eight tabs can be open."); return; }
        if (!choices.Any(p => p.Profile == profile && p.Path != null))
        {
            GoTo(0);
            Notify("That shell is unavailable. Refresh installed shells or choose a different one.", InfoBarSeverity.Warning);
            return;
        }
        launching = true;
        try
        {
            var size = GridSize();
            var id = (await CallAsync(new
            {
                op = "launch", profile, directory = path, cols = size.Columns, rows = size.Rows,
                cellWidth = PixelWidth, cellHeight = PixelHeight
            })).GetInt64();
            var item = new TabViewItem { Header = "Starting…", IsClosable = true };
            ToolTipService.SetToolTip(item, $"Start: {path}");
            var tab = new TerminalTab(id, profile, path, item);
            tabs.Add(tab);
            syncingTabs = true;
            tabStrip.TabItems.Add(item);
            syncingTabs = false;
            Activate(tab);
            DisplayProfiles();
            updates.Start();
            if (hostIndex != 1) GoTo(1);
        }
        finally { launching = false; }
    }

    private void Activate(TerminalTab? tab)
    {
        findDelay.Stop();
        active = tab;
        syncingTabs = true;
        tabStrip.SelectedItem = tab?.Item;
        syncingTabs = false;
        restoringSearch = true;
        findBar.Visibility = ShowIf(tab?.FindOpen == true);
        match.Text = "";
        find.Text = tab?.FindText ?? "";
        restoringSearch = false;
        UpdateTabState(tab);
        startText.Text = tab == null ? "" : $"Start: {tab.Directory}";
        ToolTipService.SetToolTip(startText, startText.Text);
        tabPicker.IsEnabled = tabs.Count > 1;
        bottom.IsEnabled = false;
        dimensions.Text = "";
        ClearSurface();
        PresentWorkspace();
    }

    private void UpdateTabState(TerminalTab? tab)
    {
        string status = tab?.Status ?? "";
        bool error = tab is { Live: false } && !status.StartsWith("Exited", StringComparison.Ordinal);
        paste.IsEnabled = composeText.IsEnabled = tab?.Running == true;
        stateText.Text = closingTab ? "Closing…" : error ? "Unavailable" : status;
        if (error) tabError.Message = status;
        tabError.IsOpen = error;
    }

    private void SwitchTab(int direction)
    {
        if (active == null || closingTab || reviewingPaste) return;
        int index = (tabs.IndexOf(active) + direction + tabs.Count) % tabs.Count;
        Activate(tabs[index]);
        if (hostIndex != 1) GoTo(1);
    }

    private async Task CloseTabAsync(TerminalTab tab)
    {
        if (launching || closingTab || hostDialog || reviewingPaste || !tabs.Contains(tab)) return;
        closingTab = true;
        try
        {
            bool confirmed = tab.Live;
            if (confirmed && !await ConfirmAsync("Stop this shell?",
                $"Start: {tab.Directory}\n\nClosing {tab.Item.Header} stops this shell and the processes it started. Its scrollback will be lost. Save your work first.", "Stop and close"))
                return;
            if (active == tab) stateText.Text = "Closing…";
            await CallAsync(new { op = "close", id = tab.Id, confirmed });
            int index = tabs.IndexOf(tab);
            tabs.Remove(tab);
            syncingTabs = true;
            tabStrip.TabItems.Remove(tab.Item);
            syncingTabs = false;
            if (tab == active)
                Activate(tabs.Count == 0 ? null : tabs[Math.Min(index, tabs.Count - 1)]);
            tabPicker.IsEnabled = tabs.Count > 1;
            DisplayProfiles();
            if (tabs.Count == 0)
            {
                updates.Stop();
                GoTo(0);
            }
        }
        finally { closingTab = false; UpdateTabState(active); FocusGrid(); }
    }

    private async Task PollAsync()
    {
        if (polling || tabs.Count == 0 || hostClosing || closingTab) return;
        polling = true;
        try
        {
            var target = hostIndex == 1 ? active : null;
            bool force = repaint;
            if (target != null) repaint = false;
            var data = await CallAsync(new { op = "poll", id = target?.Id, force, light = LightTerminal });
            if (hostClosing || closingTab) return;
            var reported = data.GetProperty("tabs");
            if (reported.GetArrayLength() == 0 && tabs.Count > 0 && !launching)
            {
                LoseSessions();
                return;
            }
            foreach (var row in reported.EnumerateArray())
            {
                var tab = tabs.FirstOrDefault(t => t.Id == row.GetProperty("id").GetInt64());
                if (tab == null) continue;
                tab.Live = row.GetProperty("live").GetBoolean();
                tab.Status = row.GetProperty("status").ToString();
                string flag = row.GetProperty("activity").GetBoolean() ? "● " : "";
                string title = $"{flag}{tabs.IndexOf(tab) + 1}  {row.GetProperty("name")}{(tab.Live ? "" : " · Ended")}";
                if (tab.Item.Header?.ToString() != title)
                {
                    tab.Item.Header = title;
                    AutomationProperties.SetName(tab.Item, title + (flag.Length > 0 ? ", new activity" : ""));
                }
                if (active == tab)
                {
                    UpdateTabState(tab);
                    if (!tab.Live) caret.Visibility = Visibility.Collapsed;
                }
            }
            tabCount.Text = $"{tabs.Count} / 8 tabs  ·  {tabs.Count(t => t.Live)} active";
            if (target != null && target == active && hostIndex == 1)
            {
                var frame = data.GetProperty("frame");
                if (frame.ValueKind == JsonValueKind.Object) Paint(frame);
                if (data.GetProperty("notice").GetString() is string message) Notify(message, InfoBarSeverity.Warning);
                var size = GridSize();
                var geometry = (target.Id, size.Columns, size.Rows, PixelWidth, PixelHeight);
                if (lastSize != geometry && surface.ActualWidth > 0 && surface.ActualHeight > 0)
                {
                    await CallAsync(new
                    {
                        op = "resize", id = target.Id, cols = size.Columns, rows = size.Rows,
                        cellWidth = PixelWidth, cellHeight = PixelHeight
                    });
                    lastSize = geometry;
                }
            }
            updates.Interval = TimeSpan.FromMilliseconds(hostIndex == 1 ? 40 : 450);
        }
        catch (PreviewException error) when (error.Disconnected)
        {
            LoseSessions();
        }
        finally { polling = false; }
    }

    private void LoseSessions()
    {
        updates.Stop();
        tabs.Clear();
        syncingTabs = true;
        tabStrip.TabItems.Clear();
        syncingTabs = false;
        Activate(null);
        lastSize = default;
        if (EditedSettings() != saved) recovering = EditedSettings();
        initialLoad = null;
        GoTo(0);
        Notify("Terminal engine disconnected. Sessions ended. Nothing was relaunched or replayed.", InfoBarSeverity.Error);
    }

    private void OpenSearch()
    {
        if (!AcceptingInput || active == null) return;
        active.FindOpen = true;
        findBar.Visibility = Visibility.Visible;
        find.Focus(FocusState.Programmatic);
        find.SelectAll();
    }

    private async Task HideSearchAsync()
    {
        findDelay.Stop();
        if (active == null) return;
        active.FindOpen = false;
        active.AppliedFind = "";
        findBar.Visibility = Visibility.Collapsed;
        match.Text = "";
        FocusGrid();
        await ViewAsync("clear");
    }

    private async Task FindAsync(bool previousMatch, bool automatic = false)
    {
        findDelay.Stop();
        if (active == null || !active.FindOpen) return;
        var tab = active;
        string query = find.Text;
        bool restart = automatic || query != tab.AppliedFind;
        await CallAsync(new { op = "view", id = tab.Id, action = "find", query, previous = previousMatch, restart });
        if (tab.FindOpen && tab.FindText == query) tab.AppliedFind = query;
        if (!automatic && tab == active && tab.FindOpen) find.Focus(FocusState.Programmatic);
    }

    private async Task ViewAsync(string action, int offset = 0, int lines = 0)
    {
        if (active == null) return;
        await CallAsync(new { op = "view", id = active.Id, action, offset, lines });
    }

    partial void OnPreviewClosed()
    {
        updates.Stop();
        blinkTimer.Stop();
        findDelay.Stop();
        dragScroll.Stop();
    }
}
