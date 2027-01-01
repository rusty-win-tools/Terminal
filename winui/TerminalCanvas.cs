using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Windows.UI;
using Windows.UI.Text;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private readonly Dictionary<uint, SolidColorBrush> brushes = [];
    private readonly List<(Border Box, TextBlock Text)> spans = [];
    private readonly List<Border> underlines = [];
    private readonly Border caret = new() { IsHitTestVisible = false, Visibility = Visibility.Collapsed };
    private bool LightTerminal => Root.ActualTheme == ElementTheme.Light;
    private double cellWidth = 9, cellHeight = 20;
    private int pixels = 16;
    private int PixelWidth => Math.Max(1, (int)Math.Round(cellWidth * Root.XamlRoot.RasterizationScale));
    private int PixelHeight => Math.Max(1, (int)Math.Round(cellHeight * Root.XamlRoot.RasterizationScale));

    private SolidColorBrush BrushFor(uint rgb)
    {
        if (brushes.TryGetValue(rgb, out var brush)) return brush;
        brush = new SolidColorBrush(Color.FromArgb(255, (byte)(rgb >> 16), (byte)(rgb >> 8), (byte)rgb));
        if (brushes.Count < 512) brushes[rgb] = brush;
        return brush;
    }

    private void UpdateMetrics(int font)
    {
        pixels = Math.Clamp(font, 12, 26);
        var measure = new TextBlock
        {
            FontFamily = mono, FontSize = pixels, Text = new string('0', 64), UseLayoutRounding = false
        };
        measure.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        cellWidth = Math.Max(1, measure.DesiredSize.Width / 64.0);
        cellHeight = Math.Ceiling(Math.Max(pixels * 1.25, measure.DesiredSize.Height));
        repaint = true;
    }

    private (int Columns, int Rows) GridSize() => surface.ActualWidth > 0 && surface.ActualHeight > 0
        ? (Math.Clamp((int)(surface.ActualWidth / cellWidth), 2, 480),
            Math.Clamp((int)(surface.ActualHeight / cellHeight), 1, 240))
        : (96, 25);

    private void ClearSurface()
    {
        surface.Children.Clear();
        spans.Clear();
        underlines.Clear();
        caret.Visibility = Visibility.Collapsed;
        surface.Children.Add(caret);
        Canvas.SetZIndex(caret, 2);
        leadSurrogate = null;
        StopDragging();
        consecutiveClicks = 0;
        wheelUnits = 0;
    }

    private void InputFocusChanged()
    {
        bool focused = terminal.FocusState != FocusState.Unfocused;
        if (focused)
            gridBorder.BorderBrush = new Windows.UI.ViewManagement.AccessibilitySettings().HighContrast
                ? terminal.Foreground : BrushFor(LightTerminal ? 0x673ca9u : 0xccafffu);
        else
        {
            gridBorder.ClearValue(Border.BorderBrushProperty);
            leadSurrogate = null;
            StopDragging();
        }
        caret.Opacity = 1;
        repaint = true;
    }

    private (Border Box, TextBlock Text) SpanAt(int index)
    {
        if (index < spans.Count) return spans[index];
        var text = new TextBlock
        {
            FontFamily = mono, UseLayoutRounding = false, TextWrapping = TextWrapping.NoWrap,
            VerticalAlignment = VerticalAlignment.Center, IsHitTestVisible = false, MaxLines = 1
        };
        var box = new Border { Child = text, UseLayoutRounding = false, IsHitTestVisible = false };
        spans.Add((box, text));
        surface.Children.Add(box);
        return (box, text);
    }

    private void Paint(JsonElement frame)
    {
        surface.Background = BrushFor(frame.GetProperty("background").GetUInt32());
        gridBorder.Background = surface.Background;
        int count = 0, lineCount = 0;
        foreach (var run in frame.GetProperty("spans").EnumerateArray())
        {
            var (box, text) = SpanAt(count++);
            double left = run.GetProperty("x").GetInt32() * cellWidth;
            double top = run.GetProperty("y").GetInt32() * cellHeight;
            Canvas.SetLeft(box, left);
            Canvas.SetTop(box, top);
            box.Width = run.GetProperty("width").GetInt32() * cellWidth;
            box.Height = cellHeight;
            box.Background = BrushFor(run.GetProperty("bg").GetUInt32());
            text.Foreground = BrushFor(run.GetProperty("fg").GetUInt32());
            text.FontSize = pixels;
            int style = run.GetProperty("style").GetInt32();
            text.FontWeight = (style & 1) != 0 ? Microsoft.UI.Text.FontWeights.Bold : Microsoft.UI.Text.FontWeights.Normal;
            text.FontStyle = (style & 2) != 0 ? FontStyle.Italic : FontStyle.Normal;
            text.TextDecorations = (style & 8) != 0 ? TextDecorations.Strikethrough : TextDecorations.None;
            text.Text = run.GetProperty("text").ToString();
            if (run.TryGetProperty("underline", out var color))
            {
                if (lineCount == underlines.Count)
                {
                    var stroke = new Border { IsHitTestVisible = false, Height = 3 };
                    Canvas.SetZIndex(stroke, 1);
                    underlines.Add(stroke);
                    surface.Children.Add(stroke);
                }
                var line = underlines[lineCount++];
                Canvas.SetLeft(line, left);
                Canvas.SetTop(line, top + cellHeight - 4);
                line.Width = box.Width;
                line.BorderThickness = new(0, (style & 16) != 0 ? 1 : 0, 0, 1);
                line.BorderBrush = BrushFor(color.GetUInt32());
            }
        }
        while (spans.Count > count)
        {
            surface.Children.Remove(spans[^1].Box);
            spans.RemoveAt(spans.Count - 1);
        }
        while (underlines.Count > lineCount)
        {
            surface.Children.Remove(underlines[^1]);
            underlines.RemoveAt(underlines.Count - 1);
        }
        var cursorState = frame.GetProperty("cursor");
        if (cursorState.ValueKind == JsonValueKind.Object && active?.Live == true)
        {
            bool focused = terminal.FocusState != FocusState.Unfocused;
            string shape = focused ? cursorState.GetProperty("shape").ToString() : "Block";
            double x = cursorState.GetProperty("x").GetInt32() * cellWidth;
            double y = cursorState.GetProperty("y").GetInt32() * cellHeight;
            double width = cursorState.GetProperty("width").GetInt32() * cellWidth;
            caret.Width = shape == "Bar" ? 2 : width;
            caret.Height = shape == "Underline" ? 2 : cellHeight;
            Canvas.SetLeft(caret, x);
            Canvas.SetTop(caret, y + cellHeight - caret.Height);
            var brush = BrushFor(cursorState.GetProperty("color").GetUInt32());
            var color = brush.Color;
            caret.Background = !focused ? null : shape == "Block" ?
                new SolidColorBrush(Color.FromArgb(118, color.R, color.G, color.B)) : brush;
            caret.BorderBrush = brush;
            caret.BorderThickness = new(shape == "Block" ? 1 : 0);
            caret.Opacity = 1;
            caret.Visibility = Visibility.Visible;
        }
        else caret.Visibility = Visibility.Collapsed;
        int rows = frame.GetProperty("rows").GetInt32();
        int retained = frame.GetProperty("history").GetInt32();
        int position = frame.GetProperty("offset").GetInt32();
        syncingHistory = true;
        history.Maximum = retained;
        history.ViewportSize = history.LargeChange = rows;
        history.Value = retained - position;
        history.IsEnabled = retained > 0;
        bottom.IsEnabled = position > 0;
        syncingHistory = false;
        string mode = frame.GetProperty("alternate").GetBoolean() ? "Alternate screen" : $"Scrollback {position:N0}/{retained:N0}";
        dimensions.Text = $"{frame.GetProperty("cols")} × {rows}  ·  {mode}";
        match.Text = active is { FindOpen: true } tab && tab.AppliedFind != tab.FindText ? "Finding…" :
            frame.GetProperty("found").ValueKind switch
        {
            JsonValueKind.True => "Match",
            JsonValueKind.False => "Not found",
            _ => ""
        };
        AutomationProperties.SetName(terminal, $"Terminal grid. {dimensions.Text}. Type in the focused tab.");
    }
}
