// The Java twin of `impl TypeScriptLexerBase for TsBase` in
// package-gale-typescript/src/lib.wado, so `antlr4_oracle.wado --super`
// runs ANTLR4 against the base class Gale runs against. Edit both or neither.
// `-Dtypescript.jsx=true` reads the input as `.tsx`.
import java.util.ArrayList;
import org.antlr.v4.runtime.CharStream;
import org.antlr.v4.runtime.Lexer;
import org.antlr.v4.runtime.Token;

public abstract class TypeScriptLexerBase extends Lexer {
    // What an embed holds: a template's `${ }`, a JSX attribute's or child's
    // `{ }`, or a JSX tag name's `< >`. The default mode lexes each.
    private enum EmbedKind {
        TEMPLATE,
        JSX_EXPRESSION,
        JSX_TYPE_ARGUMENTS;

        boolean nestsAngles() {
            return this == JSX_TYPE_ARGUMENTS;
        }
    }

    // A stretch the default mode lexes inside a template or a JSX tag, still
    // open, and how many of the brackets it nests are open: `{` in an
    // expression, `<` in type arguments. Its own closing bracket ends it only
    // at 0.
    private static final class Embed {
        final EmbedKind kind;
        int open = 0;

        Embed(EmbedKind kind) {
            this.kind = kind;
        }
    }

    private final boolean jsx = Boolean.getBoolean("typescript.jsx");
    private final ArrayList<Embed> embeds = new ArrayList<>();
    // Where each open template's embeds start, so a closing backtick drops
    // what its interpolations left behind.
    private final ArrayList<Integer> templateMarks = new ArrayList<>();
    private boolean strict = false;
    private int lastToken = -1;
    // Whether the last default-channel token ends an operand.
    private boolean operandEnded = false;

    public TypeScriptLexerBase(CharStream input) {
        super(input);
    }

    // A name after `.` or `?.` is a property, so it ends an operand whatever
    // token it lexes as: `x.default / 2` divides.
    @Override
    public Token emit() {
        Token t = super.emit();
        if (t.getChannel() == Token.DEFAULT_CHANNEL) {
            int ty = t.getType();
            boolean afterDot = lastToken == TypeScriptLexer.Dot || lastToken == TypeScriptLexer.QuestionMarkDot;
            operandEnded = endsOperand(ty) || afterDot && isNameStart(t.getText().codePointAt(0));
            lastToken = ty;
            if (ty == TypeScriptLexer.LessThan) {
                nest(true, 1);
            } else if (ty == TypeScriptLexer.MoreThan) {
                nest(true, -1);
            }
        }
        return t;
    }

    // Whether a token ends an operand wherever it stands: a name, a literal, a
    // closing bracket, a template's closing backtick, the end of a JSX
    // element, or a postfix `++` / `--`. A contextual keyword that may name a
    // binding counts as a name; one that may start an expression (`async`,
    // `as`, `of`, `keyof`, `yield`, `await`) does not.
    private static boolean endsOperand(int kind) {
        switch (kind) {
            case TypeScriptLexer.Identifier:
            case TypeScriptLexer.NullLiteral:
            case TypeScriptLexer.BooleanLiteral:
            case TypeScriptLexer.This:
            case TypeScriptLexer.Super:
            case TypeScriptLexer.CloseBracket:
            case TypeScriptLexer.CloseParen:
            case TypeScriptLexer.OctalIntegerLiteral:
            case TypeScriptLexer.DecimalLiteral:
            case TypeScriptLexer.HexIntegerLiteral:
            case TypeScriptLexer.BinaryIntegerLiteral:
            case TypeScriptLexer.BigHexIntegerLiteral:
            case TypeScriptLexer.BigOctalIntegerLiteral:
            case TypeScriptLexer.BigBinaryIntegerLiteral:
            case TypeScriptLexer.BigDecimalIntegerLiteral:
            case TypeScriptLexer.StringLiteral:
            case TypeScriptLexer.BackTick:
            case TypeScriptLexer.JsxTagSelfClose:
            case TypeScriptLexer.JsxClosingClose:
            case TypeScriptLexer.PlusPlus:
            case TypeScriptLexer.MinusMinus:
            case TypeScriptLexer.From:
            case TypeScriptLexer.ReadOnly:
            case TypeScriptLexer.Any:
            case TypeScriptLexer.Number:
            case TypeScriptLexer.Never:
            case TypeScriptLexer.Boolean:
            case TypeScriptLexer.String:
            case TypeScriptLexer.Unique:
            case TypeScriptLexer.Symbol:
            case TypeScriptLexer.Undefined:
            case TypeScriptLexer.Object:
            case TypeScriptLexer.TypeAlias:
            case TypeScriptLexer.Constructor:
            case TypeScriptLexer.Namespace:
            case TypeScriptLexer.Require:
            case TypeScriptLexer.Module:
            case TypeScriptLexer.Declare:
            case TypeScriptLexer.Abstract:
            case TypeScriptLexer.Is:
                return true;
            default:
                return false;
        }
    }

    private boolean inEmbed(EmbedKind kind) {
        return !embeds.isEmpty() && embeds.get(embeds.size() - 1).kind == kind;
    }

    // Whether the innermost embed is of `kind` and has none of its brackets
    // open, so its closing bracket ends it.
    private boolean atEmbedEnd(EmbedKind kind) {
        return inEmbed(kind) && embeds.get(embeds.size() - 1).open == 0;
    }

    // Counts a bracket opening (`delta` 1) or closing (-1) inside the
    // innermost embed, if it is the bracket that embed nests. A closing one at
    // 0 never reaches here: the rule that ends the embed takes it.
    private void nest(boolean angle, int delta) {
        if (embeds.isEmpty()) {
            return;
        }
        Embed e = embeds.get(embeds.size() - 1);
        if (e.kind.nestsAngles() == angle) {
            e.open += delta;
            if (e.open < 0) {
                throw new IllegalStateException("a closing bracket at depth 0 must end its embed");
            }
        }
    }

    // Whether an expression may start here: what decides both that a `/`
    // opens a regular expression and that a `<` opens JSX. Type arguments
    // hold no expression.
    private boolean expressionMayStart() {
        return !operandEnded && !inEmbed(EmbedKind.JSX_TYPE_ARGUMENTS);
    }

    protected boolean IsStartOfFile() {
        return _input.LA(-1) == -1;
    }

    protected boolean IsRegexPossible() {
        return expressionMayStart();
    }

    protected boolean IsInTemplateString() {
        return atEmbedEnd(EmbedKind.TEMPLATE);
    }

    protected boolean IsJsxPossible() {
        return jsx && expressionMayStart() && !opensTypeParameters();
    }

    // Whether the text after a `<` opens a generic arrow's type parameters, as
    // tsc reads `.tsx`: a name followed by `,` or by a default's `=` (no JSX
    // attribute is unnamed), or by `extends` and then neither `=`, `/` nor
    // `>`, which would make `extends` a JSX attribute.
    private boolean opensTypeParameters() {
        int k = skipSpace(1);
        if (!isNameStart(_input.LA(k))) {
            return false;
        }
        while (isNamePart(_input.LA(k))) {
            k++;
        }
        k = skipSpace(k);
        if (_input.LA(k) == ',' || _input.LA(k) == '=') {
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

    // Skips spaces and comments, as tsc's lookahead does.
    private int skipSpace(int from) {
        int k = from;
        while (true) {
            int c = _input.LA(k);
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                k++;
            } else if (c == '/' && _input.LA(k + 1) == '*') {
                k += 2;
                while (_input.LA(k) != -1 && !(_input.LA(k) == '*' && _input.LA(k + 1) == '/')) {
                    k++;
                }
                k += 2;
            } else if (c == '/' && _input.LA(k + 1) == '/') {
                while (_input.LA(k) != -1 && _input.LA(k) != '\n') {
                    k++;
                }
            } else {
                return k;
            }
        }
    }

    private static boolean isNameStart(int c) {
        return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c == '_' || c == '$' || c > 127;
    }

    private static boolean isNamePart(int c) {
        return isNameStart(c) || c >= '0' && c <= '9';
    }

    protected boolean IsInJsxExpression() {
        return atEmbedEnd(EmbedKind.JSX_EXPRESSION);
    }

    // A `<` right after a JSX tag's name opens its type arguments.
    protected boolean IsJsxTypeArgumentsPossible() {
        return lastToken == TypeScriptLexer.JsxIdentifier;
    }

    protected boolean IsJsxTypeArgumentsEnd() {
        return atEmbedEnd(EmbedKind.JSX_TYPE_ARGUMENTS);
    }

    protected void StartJsxTypeArguments() {
        embeds.add(new Embed(EmbedKind.JSX_TYPE_ARGUMENTS));
    }

    protected void EndJsxTypeArguments() {
        embeds.remove(embeds.size() - 1);
    }

    protected boolean IsStrictMode() {
        return strict;
    }

    protected void ProcessOpenBrace() {
        nest(false, 1);
    }

    protected void ProcessCloseBrace() {
        nest(false, -1);
    }

    protected void StartJsxExpression() {
        embeds.add(new Embed(EmbedKind.JSX_EXPRESSION));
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
        embeds.add(new Embed(EmbedKind.TEMPLATE));
    }
}
