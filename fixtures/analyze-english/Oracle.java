import org.apache.lucene.analysis.en.EnglishAnalyzer;
import org.apache.lucene.analysis.tokenattributes.CharTermAttribute;
import org.apache.lucene.analysis.tokenattributes.OffsetAttribute;
import org.apache.lucene.analysis.tokenattributes.PositionIncrementAttribute;
import org.apache.lucene.analysis.tokenattributes.TypeAttribute;

/** Lucene 10.4.0 token attributes; the named index position gap is applied explicitly. */
public final class Oracle {
    static String quote(String s) {
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }
    static void record(String name, int gap, String... texts) throws Exception {
        StringBuilder input = new StringBuilder("[");
        StringBuilder tokens = new StringBuilder("[");
        int position = -1, offset = 0, count = 0;
        try (var analyzer = new EnglishAnalyzer()) {
            for (String text : texts) {
                if (input.length() > 1) input.append(',');
                input.append(quote(text));
                try (var stream = analyzer.tokenStream("", text)) {
                    var term = stream.addAttribute(CharTermAttribute.class);
                    var offsets = stream.addAttribute(OffsetAttribute.class);
                    var increment = stream.addAttribute(PositionIncrementAttribute.class);
                    var type = stream.addAttribute(TypeAttribute.class);
                    stream.reset();
                    while (stream.incrementToken()) {
                        position += increment.getPositionIncrement();
                        if (count++ > 0) tokens.append(',');
                        tokens.append("{\"token\":").append(quote(term.toString()))
                            .append(",\"start_offset\":").append(offset + offsets.startOffset())
                            .append(",\"end_offset\":").append(offset + offsets.endOffset())
                            .append(",\"type\":").append(quote(type.type()))
                            .append(",\"position\":").append(position).append('}');
                    }
                    stream.end();
                    offset += offsets.endOffset() + analyzer.getOffsetGap("");
                    position += increment.getPositionIncrement() + gap;
                }
            }
        }
        System.out.println("{\"case\":" + quote(name) + ",\"gap\":" + gap
            + ",\"text\":" + input.append(']') + ",\"tokens\":" + tokens.append(']') + "}");
    }
    public static void main(String[] args) throws Exception {
        record("basic", 0, "The runner's ponies are running quickly");
        record("multi_global", 0, "the runners", "jumped");
        record("multi_index", 100, "the runners", "jumped");
        record("unicode_global", 0, "the", "ponies 🐎 running the", "jumped");
        record("unicode_index", 100, "the", "ponies 🐎 running the", "jumped");
    }
}
