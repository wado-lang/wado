// The Java twin of `impl RustLexerBase for RustBase` in
// package-gale-rust/src/lib.wado, so `antlr4_oracle.wado --super`
// runs ANTLR4 against the base class Gale runs against. Edit both or neither.
import org.antlr.v4.runtime.CharStream;
import org.antlr.v4.runtime.Lexer;

public abstract class RustLexerBase extends Lexer {
    public RustLexerBase(CharStream input) {
        super(input);
    }

    public boolean SOF() {
        return _input.LA(-1) == -1;
    }

    public boolean FloatLiteralPossible() {
        return _input.LA(-1) != '.' || _input.LA(-2) == '.';
    }

    public boolean FloatDotPossible() {
        int c = _input.LA(1);
        if (c == '.' || c == '_') {
            return false;
        }
        return !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z');
    }
}
