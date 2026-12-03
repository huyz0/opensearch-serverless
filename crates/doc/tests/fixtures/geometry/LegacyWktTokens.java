import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.StreamTokenizer;
import java.io.StringReader;
import java.nio.charset.StandardCharsets;

/**
 * Writes legacy-wkt-tokens.tsv: each input of legacy-wkt-token-inputs.txt
 * (Java escapes \n, \t, \r, \\ and \\uXXXX decoded), then the tokens the
 * JDK's StreamTokenizer gives it, set up as GeoWKTParser sets it up.
 *
 * javac -d /tmp/lt LegacyWktTokens.java
 * java -Dstdout.encoding=UTF-8 -cp /tmp/lt LegacyWktTokens < legacy-wkt-token-inputs.txt > legacy-wkt-tokens.tsv
 */
public class LegacyWktTokens {
    public static void main(String[] args) throws Exception {
        BufferedReader in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
        StringBuilder out = new StringBuilder();
        String line;
        while ((line = in.readLine()) != null) {
            if (line.isEmpty() || line.startsWith("//")) {
                continue;
            }
            String text = unescape(line);
            StreamTokenizer t = new StreamTokenizer(new StringReader(text));
            t.resetSyntax();
            t.wordChars('a', 'z');
            t.wordChars('A', 'Z');
            t.wordChars(128 + 32, 255);
            t.wordChars('0', '9');
            t.wordChars('-', '-');
            t.wordChars('+', '+');
            t.wordChars('.', '.');
            t.whitespaceChars(0, ' ');
            t.commentChar('#');
            out.append(line);
            while (true) {
                int type = t.nextToken();
                out.append('\t');
                if (type == StreamTokenizer.TT_EOF) {
                    out.append("EOF");
                    break;
                } else if (type == StreamTokenizer.TT_WORD) {
                    out.append("W:").append(escape(t.sval));
                } else {
                    out.append("C:").append(type);
                }
            }
            out.append('\n');
        }
        System.out.print(out);
    }

    static String unescape(String s) {
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c != '\\') {
                b.append(c);
                continue;
            }
            char n = s.charAt(++i);
            switch (n) {
                case 'n': b.append('\n'); break;
                case 't': b.append('\t'); break;
                case 'r': b.append('\r'); break;
                case '\\': b.append('\\'); break;
                case 'u': b.append((char) Integer.parseInt(s.substring(i + 1, i + 5), 16)); i += 4; break;
                default: throw new IllegalArgumentException(s);
            }
        }
        return b.toString();
    }

    static String escape(String s) {
        StringBuilder b = new StringBuilder();
        for (char c : s.toCharArray()) {
            if (c >= 0x21 && c < 0x7f && c != '\\') {
                b.append(c);
            } else {
                b.append(String.format("\\u%04x", (int) c));
            }
        }
        return b.toString();
    }
}
