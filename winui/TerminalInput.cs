using System.Text;
using System.Text.Json;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;
using Windows.Foundation;
using Windows.System;
using Windows.UI.Core;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private const int MaxPasteBytes = 32 * 1024;
    private char? leadSurrogate;
    private bool reviewingPaste;
    private long? dragTab;
    private long lastClick, lastMove;
    private int consecutiveClicks, clickCol, clickRow, wheelUnits;
    private bool clickRight, dragging, scrollingDrag;
    private Point dragPoint;
    private readonly DispatcherTimer dragScroll = new() { Interval = TimeSpan.FromMilliseconds(38) };

    private bool AcceptingInput => hostIndex == 1 && active != null && !closingTab && !launching && !hostClosing &&
        !hostCheckingClose && !hostDialog && !reviewingPaste;

    private static bool Held(VirtualKey key) =>
        (InputKeyboardSource.GetKeyStateForCurrentThread(key) & CoreVirtualKeyStates.Down) != 0;

    private void AttachInput()
    {
        AutomationProperties.SetName(terminal, "Interactive terminal grid");
        terminal.GotFocus += (_, _) => InputFocusChanged();
        terminal.LostFocus += (_, _) => InputFocusChanged();
        terminal.ContextFlyout = GridMenu();
        terminal.PreviewKeyDown += TerminalKey;
        terminal.CharacterReceived += TerminalCharacter;
        terminal.PointerPressed += StartSelection;
        terminal.PointerMoved += ExtendSelection;
        terminal.PointerCaptureLost += (_, _) => StopDragging();
        terminal.PointerCanceled += (_, _) => StopDragging();
        dragScroll.Tick += async (_, _) =>
        {
            if (!AcceptingInput || dragTab == null || active?.Id != dragTab) { StopDragging(); return; }
            if (scrollingDrag) return;
            try
            {
                scrollingDrag = true;
                int scroll = dragPoint.Y < 0 ? 1 : -1;
                await GuardAsync(() => ExtendToAsync(dragTab.Value, dragPoint, scroll));
            }
            finally { scrollingDrag = false; }
        };
        terminal.PointerReleased += async (_, args) =>
        {
            if (dragTab is not long id) return;
            var point = args.GetCurrentPoint(surface).Position;
            var (col, row, right) = CellAt(point);
            bool extend = dragging || col != clickCol || row != clickRow || right != clickRight;
            args.Handled = true;
            terminal.ReleasePointerCapture(args.Pointer);
            StopDragging();
            if (!AcceptingInput || active?.Id != id) return;
            if (extend) await GuardAsync(() => ExtendToAsync(id, point, 0));
            else if (consecutiveClicks == 1) await GuardAsync(() => ViewAsync("clear"));
        };
        terminal.PointerWheelChanged += async (_, args) =>
        {
            if (!AcceptingInput) return;
            var properties = args.GetCurrentPoint(surface).Properties;
            if (properties.IsHorizontalMouseWheel || properties.MouseWheelDelta == 0) return;
            int wheel = properties.MouseWheelDelta;
            args.Handled = true;
            if (Held(VirtualKey.Control)) ResizeFont(Math.Sign(wheel));
            else
            {
                wheelUnits += wheel;
                int lines = Math.DivRem(wheelUnits, 40, out wheelUnits);
                if (lines != 0) await GuardAsync(() => ViewAsync("wheel", lines: lines));
            }
        };
        surface.SizeChanged += (_, args) =>
        {
            surface.Clip = new RectangleGeometry { Rect = new Rect(0, 0, args.NewSize.Width, args.NewSize.Height) };
            repaint = true;
        };
    }

    private MenuFlyout GridMenu(bool includeFind = true)
    {
        var menu = new MenuFlyout();
        MenuFlyoutItem Add(string text, Func<Task> action)
        {
            var entry = new MenuFlyoutItem { Text = text };
            entry.Click += async (_, _) => await GuardAsync(action);
            menu.Items.Add(entry);
            return entry;
        }
        Add("Copy selection", () => CopyAsync(false));
        var pasteText = Add("Review paste…", PasteAsync);
        var compose = Add("Compose text…", ComposeAsync);
        menu.Items.Add(new MenuFlyoutSeparator());
        Add("Select all retained text", async () => { await ViewAsync("all"); FocusGrid(); });
        Add("Clear selection", async () => { await ViewAsync("clear"); FocusGrid(); });
        if (includeFind) Add("Find in output", () => { OpenSearch(); return Task.CompletedTask; });
        menu.Opening += (_, _) => pasteText.IsEnabled = compose.IsEnabled = active?.Running == true;
        return menu;
    }

    private void ResizeFont(int delta)
    {
        fontSize.Value = delta == 0 ? 16 : Math.Clamp(pixels + delta, 12, 26);
    }

    private async void TerminalCharacter(UIElement sender, CharacterReceivedRoutedEventArgs args)
    {
        if (!AcceptingInput || active == null) return;
        uint value = args.Character;
        args.Handled = true;
        bool alt = Held(VirtualKey.Menu);
        bool ctrl = Held(VirtualKey.Control);
        if ((value <= char.MaxValue && char.IsControl((char)value)) || ctrl && !alt) { leadSurrogate = null; return; }
        if (!active.Running) { Notify("This shell is not accepting input."); return; }
        string text;
        if (value > char.MaxValue)
        {
            if (!Rune.TryCreate((int)value, out var scalar)) return;
            text = scalar.ToString();
        }
        else if (char.IsHighSurrogate((char)value)) { leadSurrogate = (char)value; return; }
        else if (char.IsLowSurrogate((char)value))
        {
            if (leadSurrogate is not char high) return;
            text = new string([high, (char)value]);
        }
        else text = ((char)value).ToString();
        leadSurrogate = null;
        long id = active.Id;
        await GuardAsync(() => CallAsync(new { op = "char", id, text, alt = alt && !ctrl }));
    }

    private async void TerminalKey(object sender, KeyRoutedEventArgs args)
    {
        if (!AcceptingInput || active == null) return;
        bool ctrl = Held(VirtualKey.Control);
        bool shift = Held(VirtualKey.Shift);
        bool alt = Held(VirtualKey.Menu);
        int code = (int)args.Key;
        if (alt && args.Key == VirtualKey.F4) return;
        if (active.FindOpen && args.Key == VirtualKey.Escape)
        {
            args.Handled = true;
            await GuardAsync(HideSearchAsync);
            return;
        }
        if (ctrl && !alt && args.Key == VirtualKey.V || shift && args.Key == VirtualKey.Insert)
        {
            args.Handled = true;
            await GuardAsync(PasteAsync);
            return;
        }
        if (ctrl && !alt && args.Key is VirtualKey.C or VirtualKey.Insert)
        {
            args.Handled = true;
            await GuardAsync(() => CopyAsync(!shift && args.Key == VirtualKey.C));
            return;
        }
        if (ctrl && !alt && (args.Key is VirtualKey.Tab or VirtualKey.B or VirtualKey.Number1 or VirtualKey.Number2 or VirtualKey.Number3 or VirtualKey.Number4
            || shift && args.Key is VirtualKey.T or VirtualKey.N or VirtualKey.W or VirtualKey.F or VirtualKey.A)) return;
        if (shift && !ctrl && !alt && code is >= 33 and <= 36)
        {
            args.Handled = true;
            string action = code switch { 33 => "pageUp", 34 => "pageDown", 35 => "bottom", _ => "top" };
            await GuardAsync(() => ViewAsync(action));
            return;
        }
        bool special = code is 8 or 9 or 13 or 27 or (>= 33 and <= 40) or 45 or 46 or (>= 112 and <= 123);
        bool control = ctrl && !alt && code is 32 or 50 or 54 or (>= 65 and <= 90) or 191 or 219 or 220 or 221;
        if (!special && !control) return;
        args.Handled = true;
        if (!active.Running) { Notify("This shell is not accepting input."); return; }
        long id = active.Id;
        await GuardAsync(() => CallAsync(new { op = "key", id, code, shift, ctrl, alt }));
    }

    private (int Col, int Row, bool Right) CellAt(Point point)
    {
        var size = GridSize();
        double col = Math.Max(0, point.X / cellWidth);
        return (Math.Min(size.Columns - 1, (int)col), Math.Clamp((int)(point.Y / cellHeight), 0, size.Rows - 1),
            col >= size.Columns || col % 1 >= 0.5);
    }

    private async void StartSelection(object sender, PointerRoutedEventArgs args)
    {
        if (!AcceptingInput || active == null) return;
        var point = args.GetCurrentPoint(surface);
        if (!point.Properties.IsLeftButtonPressed) return;
        args.Handled = true;
        terminal.Focus(FocusState.Pointer);
        var (col, row, right) = CellAt(point.Position);
        long now = Environment.TickCount64;
        consecutiveClicks = col == clickCol && row == clickRow && now - lastClick < 450 ? consecutiveClicks % 3 + 1 : 1;
        (clickCol, clickRow, clickRight, lastClick) = (col, row, right, now);
        string kind = Held(VirtualKey.Menu) ? "block" : consecutiveClicks switch { 2 => "word", 3 => "line", _ => "simple" };
        dragging = false;
        dragTab = active.Id;
        terminal.CapturePointer(args.Pointer);
        await GuardAsync(() => CallAsync(new { op = "view", id = dragTab, action = "start", col, row, right, kind }));
    }

    private async void ExtendSelection(object sender, PointerRoutedEventArgs args)
    {
        if (!AcceptingInput || dragTab == null || dragTab != active?.Id) return;
        var point = args.GetCurrentPoint(surface);
        if (!point.Properties.IsLeftButtonPressed) { StopDragging(); return; }
        args.Handled = true;
        dragPoint = point.Position;
        bool outside = dragPoint.Y < 0 || dragPoint.Y >= surface.ActualHeight;
        if (!outside) dragScroll.Stop();
        else if (!dragScroll.IsEnabled) dragScroll.Start();
        var hit = CellAt(dragPoint);
        if (!dragging && !outside && hit == (clickCol, clickRow, clickRight)) return;
        dragging = true;
        long now = Environment.TickCount64;
        if (now - lastMove < 12) return;
        lastMove = now;
        long id = dragTab.Value;
        await GuardAsync(() => ExtendToAsync(id, dragPoint, 0));
    }

    private Task ExtendToAsync(long id, Point point, int scroll)
    {
        var (col, row, right) = CellAt(point);
        return CallAsync(new { op = "view", id, action = "extend", col, row, right, scroll });
    }

    private void StopDragging()
    {
        dragScroll.Stop();
        dragTab = null;
        dragging = false;
    }

    private async Task CopyAsync(bool interrupt)
    {
        if (!AcceptingInput || active == null) return;
        var result = await CallAsync(new { op = "copy", id = active.Id, interrupt = interrupt && active.Running });
        if (result.ValueKind == JsonValueKind.String)
        {
            var data = new DataPackage();
            data.SetText(result.ToString());
            Clipboard.SetContent(data);
            Notify("Selection copied.");
        }
        FocusGrid();
    }

    private Task PasteAsync() => ReviewTextAsync(false);
    private Task ComposeAsync() => ReviewTextAsync(true);

    private async Task<string?> GetTextAsync(bool compose)
    {
        if (!compose)
        {
            var data = Clipboard.GetContent();
            if (!data.Contains(StandardDataFormats.Text)) { Notify("The clipboard has no text."); return null; }
            return await data.GetTextAsync();
        }
        var editor = new TextBox
        {
            Header = "Text to review", AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, FontFamily = mono,
            MaxLength = MaxPasteBytes, MinHeight = 110, MaxHeight = 220, IsSpellCheckEnabled = false, IsTextPredictionEnabled = false
        };
        var count = RustyUi.Cell($"0 / {MaxPasteBytes:N0} UTF-8 bytes", true, true);
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme, Title = "Compose text",
            Content = Stack(Hint("Use your keyboard or IME. Nothing goes to the terminal until you review and confirm a single line."), editor, count),
            PrimaryButtonText = "Review", CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
        };
        editor.TextChanged += (_, _) =>
        {
            int bytes = Encoding.UTF8.GetByteCount(editor.Text);
            dialog.IsPrimaryButtonEnabled = bytes <= MaxPasteBytes;
            count.Text = dialog.IsPrimaryButtonEnabled ? $"{bytes:N0} / {MaxPasteBytes:N0} UTF-8 bytes"
                : $"Over the limit by {bytes - MaxPasteBytes:N0} UTF-8 bytes";
        };
        dialog.Opened += (_, _) => editor.Focus(FocusState.Programmatic);
        hostDialog = true;
        try { return await dialog.ShowAsync() == ContentDialogResult.Primary ? editor.Text : null; }
        finally { hostDialog = false; }
    }

    private async Task ReviewTextAsync(bool compose)
    {
        if (!AcceptingInput || active?.Running != true) return;
        var tab = active;
        reviewingPaste = true;
        bool pending = false;
        try
        {
            if (await GetTextAsync(compose) is not string text) return;
            if (hostDialog || hostClosing || active != tab || hostIndex != 1) return;
            if (Encoding.UTF8.GetByteCount(text) > MaxPasteBytes)
                throw new InvalidDataException("Choose up to 32 KiB of text to paste.");
            var review = await CallAsync(new { op = "preparePaste", id = tab.Id, text });
            pending = true;
            if (hostDialog || hostClosing || active != tab || hostIndex != 1) return;
            string notice = review.GetProperty("cleaned").GetBoolean()
                ? "Line breaks, control characters and directional marks were replaced with spaces." : "Review this single line.";
            var shown = new TextBlock
            {
                FontFamily = mono, Text = review.GetProperty("text").ToString(), TextWrapping = TextWrapping.Wrap,
                IsTextSelectionEnabled = true
            };
            var content = Scroll(RustyUi.Inset(shown));
            content.MaxHeight = Math.Max(145, Root.ActualHeight - 375);
            var dialog = new ContentDialog
            {
                XamlRoot = Root.XamlRoot, RequestedTheme = Root.RequestedTheme, Title = $"Paste into {tab.Item.Header}?",
                Content = Stack(Hint(notice + " No Enter is appended. Programs in raw-input mode can act immediately."), content),
                PrimaryButtonText = "Paste text", CloseButtonText = "Cancel", DefaultButton = ContentDialogButton.Close
            };
            hostDialog = true;
            bool accept;
            try { accept = await dialog.ShowAsync() == ContentDialogResult.Primary; }
            finally { hostDialog = false; }
            if (accept && active == tab && hostIndex == 1 && tab.Running)
            {
                await CallAsync(new { op = "approvePaste", id = tab.Id, review = review.GetProperty("review").GetUInt64() });
                pending = false;
            }
            else if (accept) Notify("The original tab is unavailable. No text was sent.");
        }
        finally
        {
            try { if (pending && !hostClosing) await CallAsync(new { op = "cancelPaste" }); }
            finally { reviewingPaste = false; FocusGrid(); }
        }
    }
}
