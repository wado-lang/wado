// The Java twin of `impl TypeScriptLexerBase for TsBase` in
// package-gale-typescript/src/lib.wado, so `antlr4_oracle.wado --super`
// runs ANTLR4 against the base class Gale runs against. Edit both or neither.
// `-Dtypescript.jsx=true` reads the input as `.tsx`.
import java.util.ArrayList;
import org.antlr.v4.runtime.CharStream;
import org.antlr.v4.runtime.Lexer;
import org.antlr.v4.runtime.Token;

public abstract class TypeScriptLexerBase extends Lexer {
    // An expression embedded in a template's `${ }` or a JSX `{ }`, still
    // open, and how many plain `{` are open inside it. A `}` ends it only at 0.
    private static final class Embed {
        final boolean jsx;
        int braces = 0;

        Embed(boolean jsx) {
            this.jsx = jsx;
        }
    }

    private final boolean jsx = Boolean.getBoolean("typescript.jsx");
    private final ArrayList<Embed> embeds = new ArrayList<>();
    // Where each open template's embeds start, so a closing backtick drops
    // what its interpolations left behind.
    private final ArrayList<Integer> templateMarks = new ArrayList<>();
    private boolean strict = false;
    private int lastToken = -1;

    public TypeScriptLexerBase(CharStream input) {
        super(input);
    }

    @Override
    public Token emit() {
        Token t = super.emit();
        if (t.getChannel() == Token.DEFAULT_CHANNEL) {
            lastToken = t.getType();
        }
        return t;
    }

    // Whether a token ends an operand, so a following `/` is a division rather
    // than the start of a regular expression.
    private static boolean endsOperand(int kind) {
        switch (kind) {
            case TypeScriptLexer.Identifier:
            case TypeScriptLexer.NullLiteral:
            case TypeScriptLexer.BooleanLiteral:
            case TypeScriptLexer.This:
            case TypeScriptLexer.CloseBracket:
            case TypeScriptLexer.CloseParen:
            case TypeScriptLexer.OctalIntegerLiteral:
            case TypeScriptLexer.DecimalLiteral:
            case TypeScriptLexer.HexIntegerLiteral:
            case TypeScriptLexer.StringLiteral:
            case TypeScriptLexer.PlusPlus:
            case TypeScriptLexer.MinusMinus:
                return true;
            default:
                return false;
        }
    }

    // Whether an expression may start after a token, so a `<` there opens JSX
    // rather than comparing.
    private static boolean startsExpression(int kind) {
        switch (kind) {
            case TypeScriptLexer.Assign:
            case TypeScriptLexer.Colon:
            case TypeScriptLexer.Comma:
            case TypeScriptLexer.Default:
            case TypeScriptLexer.QuestionMark:
            case TypeScriptLexer.Return:
            case TypeScriptLexer.OpenBrace:
            case TypeScriptLexer.OpenParen:
            case TypeScriptLexer.OpenBracket:
            case TypeScriptLexer.Yield:
            case TypeScriptLexer.ARROW:
            case TypeScriptLexer.And:
            case TypeScriptLexer.Or:
            case TypeScriptLexer.NullCoalesce:
            case TypeScriptLexer.Not:
                return true;
            default:
                return false;
        }
    }

    // Whether the innermost embed is of the kind `jsx` names and has no plain
    // `{` open, so a `}` ends it.
    private boolean atEmbedEnd(boolean jsx) {
        if (embeds.isEmpty()) {
            return false;
        }
        Embed e = embeds.get(embeds.size() - 1);
        return e.jsx == jsx && e.braces == 0;
    }

    protected boolean IsStartOfFile() {
        return _input.LA(-1) == -1;
    }

    protected boolean IsRegexPossible() {
        return !endsOperand(lastToken);
    }

    protected boolean IsInTemplateString() {
        return atEmbedEnd(false);
    }

    protected boolean IsJsxPossible() {
        return jsx && startsExpression(lastToken) && !opensTypeParameters();
    }

    // Whether the text after a `<` opens a generic arrow's type parameters, as
    // tsc reads `.tsx`: a name followed by `,`, or by `extends` and then
    // neither `=`, `/` nor `>`, which would make `extends` a JSX attribute.
    private boolean opensTypeParameters() {
        int k = skipSpace(1);
        if (!isNameStart(_input.LA(k))) {
            return false;
        }
        while (isNamePart(_input.LA(k))) {
            k++;
        }
        k = skipSpace(k);
        if (_input.LA(k) == ',') {
            return true;
        }
        for (char c : "extends".toCharArray()) {
            if (_input.LA(k) != c) {
                return false;
            }
            k++;
        }
        if (isNamePart(_input.LA(k))) {
            return false;
        }
        int next = _input.LA(skipSpace(k));
        return next != '=' && next != '/' && next != '>';
    }

    private int skipSpace(int from) {
        int k = from;
        while (_input.LA(k) == ' ' || _input.LA(k) == '\t' || _input.LA(k) == '\n' || _input.LA(k) == '\r') {
            k++;
        }
        return k;
    }

    private static boolean isNameStart(int c) {
        return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c == '_' || c == '$' || c > 127;
    }

    private static boolean isNamePart(int c) {
        return isNameStart(c) || c >= '0' && c <= '9';
    }

    protected boolean IsInJsxExpression() {
        return atEmbedEnd(true);
    }

    protected boolean IsStrictMode() {
        return strict;
    }

    protected void ProcessOpenBrace() {
        if (!embeds.isEmpty()) {
            embeds.get(embeds.size() - 1).braces++;
        }
    }

    protected void ProcessCloseBrace() {
        if (!embeds.isEmpty() && embeds.get(embeds.size() - 1).braces > 0) {
            embeds.get(embeds.size() - 1).braces--;
        }
    }

    protected void StartJsxExpression() {
        embeds.add(new Embed(true));
    }

    protected void EndJsxExpression() {
        embeds.remove(embeds.size() - 1);
    }

    protected void ProcessStringLiteral() {
        String text = getText();
        if (text.equals("'use strict'") || text.equals("\"use strict\"")) {
            strict = true;
        }
    }

    protected void IncreaseTemplateDepth() {
        templateMarks.add(embeds.size());
    }

    protected void DecreaseTemplateDepth() {
        if (!templateMarks.isEmpty()) {
            int mark = templateMarks.remove(templateMarks.size() - 1);
            while (embeds.size() > mark) {
                embeds.remove(embeds.size() - 1);
            }
        }
    }

    protected void StartTemplateString() {
        embeds.add(new Embed(false));
    }
}
