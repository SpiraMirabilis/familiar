using System.Text.Json.Nodes;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.System;

namespace Familiar;

/// <summary>The input box under an output area: several lines, history, spell checking, and a
/// password box that takes over when the server turns echo off.</summary>
internal sealed class InputBox : UserControl
{
    private readonly TextBox box = new()
    {
        AcceptsReturn = true,
        TextWrapping = TextWrapping.Wrap,
        IsTextPredictionEnabled = false,
        PlaceholderText = "Type a command",
    };
    private readonly TextBlock ghost = new()
    {
        IsHitTestVisible = false,
        Visibility = Visibility.Collapsed,
        HorizontalAlignment = HorizontalAlignment.Left,
        VerticalAlignment = VerticalAlignment.Top,
        TextWrapping = TextWrapping.NoWrap,
        TextTrimming = TextTrimming.CharacterEllipsis,
        Foreground = Form.Brush("TextFillColorTertiaryBrush"),
    };
    private readonly PasswordBox password = new() { PlaceholderText = "Password", Visibility = Visibility.Collapsed };
    private readonly History history;
    private string? historyWorld;
    private bool historyCompletion;
    private bool recalled;
    private bool updating;
    /// <summary>Composing an accented or CJK character: the keys belong to the input method.</summary>
    private bool composing;

    /// <summary>(text, secret). Secret text is a password: never echoed, logged or kept in history.</summary>
    public event Action<string, bool>? Submitted;
    /// <summary>Sees every key first, for keyboard macros. True means it was used.</summary>
    public Func<KeyRoutedEventArgs, bool>? Key;
    /// <summary>Page Up (true) or Page Down, for scrolling the output.</summary>
    public event Action<bool>? Page;
    /// <summary>Ctrl+C with nothing selected here: copy what's selected in the output. True if it did.</summary>
    public Func<bool>? CopyOutput;
    public event Action<string>? InputChanged;
    public Func<string, List<string>>? CompleteWord;
    private (List<string> Matches, int Index)? tabCycle;

    public InputBox(FontSpec font, int historySize, bool spellcheck, bool historyCompletion = false, string? historyWorld = null)
    {
        this.historyCompletion = historyCompletion;
        this.historyWorld = historyWorld;
        history = new History(historySize);
        if (historyCompletion && historyWorld is not null) LoadHistory();
        box.IsSpellCheckEnabled = spellcheck;
        ScrollViewer.SetVerticalScrollBarVisibility(box, ScrollBarVisibility.Auto);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(box, "Input");
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(password, "Password");
        var root = new Grid();
        root.Children.Add(box);
        root.Children.Add(ghost);
        root.Children.Add(password);
        Content = root;
        Font = font;

        box.PreviewKeyDown += OnKeyDown;
        box.TextChanged += (_, _) =>
        {
            if (!updating)
            {
                history.Reset();
                recalled = false;
                tabCycle = null;
            }
            UpdateGhost();
            InputChanged?.Invoke(Text);
        };
        box.SelectionChanged += (_, _) => UpdateGhost();
        box.SizeChanged += (_, _) => UpdateGhost();
        box.Loaded += (_, _) => FocusIfWanted();
        password.Loaded += (_, _) => FocusIfWanted();
        LayoutUpdated += (_, _) => FocusIfWanted();
        box.TextCompositionStarted += (_, _) => { composing = true; ghost.Visibility = Visibility.Collapsed; };
        box.TextCompositionEnded += (_, _) => { composing = false; UpdateGhost(); };
        // Plain text only, with Unix line ends, whatever is pasted.
        box.Paste += async (_, e) =>
        {
            e.Handled = true;
            var content = Windows.ApplicationModel.DataTransfer.Clipboard.GetContent();
            if (!content.Contains(Windows.ApplicationModel.DataTransfer.StandardDataFormats.Text)) return;
            var text = (await content.GetTextAsync()).Replace("\r\n", "\r").Replace('\n', '\r').TrimEnd('\r');
            var at = box.SelectionStart;
            box.SelectedText = text;
            box.Select(at + text.Length, 0);
        };
        password.PreviewKeyDown += (_, e) =>
        {
            if (e.Key != VirtualKey.Enter) return;
            e.Handled = true;
            var secret = password.Password;
            password.Password = "";
            Submitted?.Invoke(secret, true);
        };
    }

    public FontSpec Font
    {
        set
        {
            var family = new FontFamily(value.Family);
            box.FontFamily = family;
            box.FontSize = value.Size;
            ghost.FontFamily = family;
            ghost.FontSize = value.Size;
            password.FontSize = value.Size;
            // As tall as its text, from one line up to eight.
            box.MaxHeight = value.Size * 1.35 * 8 + 16;
            UpdateGhost();
        }
    }

    public bool Spellcheck
    {
        set => box.IsSpellCheckEnabled = value;
    }

    public int HistorySize
    {
        set => history.Limit = Math.Max(value, 1);
    }

    public string? HistoryWorldName
    {
        set => historyWorld = value;
    }

    public bool HistoryCompletion
    {
        get => historyCompletion;
        set
        {
            if (historyCompletion == value) return;
            historyCompletion = value;
            history.Reset();
            recalled = false;
            if (value && history.Entries.Count == 0 && historyWorld is not null) LoadHistory();
            UpdateGhost();
        }
    }

    private void LoadHistory()
    {
        if (historyWorld is null) return;
        var reply = Core.Send("history.load", Json.Args(("world", historyWorld), ("limit", history.Limit)));
        history.Load(reply.Arr("entries").Select(e => e is JsonValue v && v.TryGetValue<string>(out var s) ? s : "").Where(s => s.Length > 0));
    }

    private void SaveHistory(string entered)
    {
        if (!historyCompletion || historyWorld is null) return;
        var arr = new JsonArray();
        arr.Add(entered);
        Core.Send("history.save", Json.Args(("world", historyWorld), ("entries", arr), ("limit", history.Limit)));
    }

    /// <summary>What was typed before, oldest first, for searching the history.</summary>
    public IReadOnlyList<string> PastCommands => history.Entries;

    public bool IsPassword => password.Visibility == Visibility.Visible;

    public void SetPasswordMode(bool on)
    {
        if (on == IsPassword) return;
        var focused = HasFocus;
        password.Password = "";
        password.Visibility = on ? Visibility.Visible : Visibility.Collapsed;
        box.Visibility = on ? Visibility.Collapsed : Visibility.Visible;
        if (on) ghost.Visibility = Visibility.Collapsed;
        else UpdateGhost();
        if (focused) FocusInput();
    }

    public bool HasFocus => box.FocusState != FocusState.Unfocused || password.FocusState != FocusState.Unfocused;

    /// <summary>Puts the keyboard here. Asked for before the box is on screen (a tab that's just
    /// been made), it happens as soon as it is.</summary>
    public void FocusInput()
    {
        Control target = IsPassword ? password : box;
        if (target.IsLoaded && target.Focus(FocusState.Programmatic)) return;
        wantsFocus = true;
    }

    private bool wantsFocus;

    private void FocusIfWanted()
    {
        if (!wantsFocus) return;
        Control target = IsPassword ? password : box;
        if (target.IsLoaded && target.Focus(FocusState.Programmatic)) wantsFocus = false;
    }

    /// <summary>The text, with lines separated by "\n" (the text box itself uses "\r").</summary>
    public string Text
    {
        get => box.Text.Replace("\r\n", "\n").Replace('\r', '\n');
        set
        {
            box.Text = value.Replace("\r\n", "\r").Replace('\n', '\r');
            box.Select(box.Text.Length, 0);
        }
    }

    /// <summary>Types text at the cursor (the user started typing with the output focused).</summary>
    public void Insert(string text)
    {
        FocusInput();
        if (IsPassword)
        {
            password.Password += text;
            return;
        }
        var at = box.SelectionStart;
        box.SelectedText = text;
        box.Select(at + text.Length, 0);
    }

    private void SetRecalledText(string value, bool browsing)
    {
        updating = true;
        Text = value;
        updating = false;
        recalled = browsing;
        UpdateGhost();
    }

    private string? CurrentHistorySuggestion()
    {
        if (!historyCompletion || recalled || IsPassword || composing) return null;
        var raw = box.Text;
        if (raw.Length == 0 || raw.EndsWith('\r') || box.SelectionLength > 0 || box.SelectionStart != raw.Length) return null;
        return history.Suggest(Text);
    }

    private bool AcceptHistorySuggestion()
    {
        if (CurrentHistorySuggestion() is not { } suffix) return false;
        Text = Text + suffix;
        return true;
    }

    private void UpdateGhost()
    {
        if (CurrentHistorySuggestion() is not { } suffix)
        {
            ghost.Visibility = Visibility.Collapsed;
            return;
        }
        var nl = suffix.IndexOf('\n');
        var display = nl >= 0 ? suffix[..nl] + "…" : suffix;
        var raw = box.Text;
        if (raw.Length == 0 || box.ActualWidth <= 0)
        {
            ghost.Visibility = Visibility.Collapsed;
            return;
        }
        var rect = box.GetRectFromCharacterIndex(raw.Length - 1, trailingEdge: true);
        var x = rect.X + rect.Width;
        var avail = box.ActualWidth - x - 10;
        if (avail <= 0 || double.IsNaN(x) || double.IsNaN(rect.Y))
        {
            ghost.Visibility = Visibility.Collapsed;
            return;
        }
        ghost.Text = display;
        ghost.Margin = new Thickness(x, rect.Y, 10, 0);
        ghost.MaxWidth = avail;
        ghost.Visibility = Visibility.Visible;
    }

    private static bool LooksLikeLogin(string text)
    {
        return text.Split(new[] { '\n', '\r' }).Any(IsLoginLine);
    }

    private static bool IsLoginLine(string text)
    {
        var words = text.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries);
        if (words.Length < 3) return false;
        var verb = words[0].ToLowerInvariant();
        return verb.Length >= 2 && ("connect".StartsWith(verb, StringComparison.Ordinal) || "create".StartsWith(verb, StringComparison.Ordinal));
    }

    private void Submit()
    {
        var entered = Text;
        ghost.Visibility = Visibility.Collapsed;
        Text = "";
        if (!LooksLikeLogin(entered))
        {
            history.Push(entered);
            SaveHistory(entered);
        }
        Submitted?.Invoke(entered, false);
    }

    /// <summary>Which line the cursor is on, and how many there are.</summary>
    private (int Line, int Count) CursorLine
    {
        get
        {
            var text = box.Text;
            var before = text.AsSpan(0, Math.Min(box.SelectionStart, text.Length));
            return (before.Count('\r'), text.AsSpan().Count('\r') + 1);
        }
    }

    private bool TryCompleteWord()
    {
        if (box.SelectionLength != 0) return false;
        var pos = Math.Min(box.SelectionStart, box.Text.Length);
        var wordStart = pos;
        while (wordStart > 0)
        {
            var c = box.Text[wordStart - 1];
            if (char.IsLetterOrDigit(c) || c is '_' or '-' or '\'' or '/') wordStart--;
            else break;
        }
        var word = box.Text[wordStart..pos];
        if (word.Length == 0) return false;
        string replacement;
        if (tabCycle is { } cycle && cycle.Matches.Count > 0 && cycle.Matches[cycle.Index] == word)
        {
            var next = (cycle.Index + 1) % cycle.Matches.Count;
            tabCycle = (cycle.Matches, next);
            replacement = cycle.Matches[next];
        }
        else
        {
            var matches = CompleteWord?.Invoke(word);
            if (matches is null || matches.Count == 0) return false;
            tabCycle = (matches, 0);
            replacement = matches[0];
        }
        updating = true;
        box.Text = string.Concat(box.Text.AsSpan(0, wordStart), replacement, box.Text.AsSpan(pos));
        box.Select(wordStart + replacement.Length, 0);
        updating = false;
        UpdateGhost();
        InputChanged?.Invoke(Text);
        return true;
    }

    private void OnKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (composing) return;
        if (Keys.Ctrl && e.Key == VirtualKey.C && box.SelectionLength == 0 && CopyOutput?.Invoke() == true)
        {
            e.Handled = true;
            return;
        }
        if (Key?.Invoke(e) == true)
        {
            e.Handled = true;
            return;
        }
        var control = Keys.Ctrl;
        switch (e.Key)
        {
            // Shift+Enter and Alt+Enter start a new line.
            case VirtualKey.Enter when !Keys.Shift && !Keys.Alt && !control:
                Submit();
                e.Handled = true;
                break;
            case VirtualKey.Tab when !Keys.Shift && !Keys.Alt && !control && (AcceptHistorySuggestion() || TryCompleteWord()):
                e.Handled = true;
                break;
            case VirtualKey.Up when control || CursorLine.Line == 0:
            {
                var next = historyCompletion ? history.OlderMatching(Text) : history.Older(Text);
                if (next is not null) SetRecalledText(next, history.IsBrowsing);
                e.Handled = true;
                break;
            }
            case VirtualKey.Down when control || CursorLine.Line == CursorLine.Count - 1:
            {
                var next = historyCompletion ? history.NewerMatching() : history.Newer();
                if (next is not null) SetRecalledText(next, history.IsBrowsing);
                e.Handled = true;
                break;
            }
            case VirtualKey.PageUp or VirtualKey.PageDown:
                Page?.Invoke(e.Key == VirtualKey.PageUp);
                e.Handled = true;
                break;
            case VirtualKey.Escape:
                history.Reset();
                recalled = false;
                Text = "";
                e.Handled = true;
                break;
        }
    }
}
