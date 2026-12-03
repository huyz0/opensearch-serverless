// Writes hex-doubles.tsv: hexadecimal floating-point strings and the bits of
// Double.parseDouble's result, or "!" where it throws. Fixed seed.
//
//   javac -d /tmp/hex HexDoubles.java && java -cp /tmp/hex HexDoubles > hex-doubles.tsv

import java.util.Random;

public class HexDoubles {
    static void row(String s) {
        String out;
        try {
            out = Long.toHexString(Double.doubleToRawLongBits(Double.parseDouble(s)));
        } catch (NumberFormatException e) {
            out = "!";
        }
        System.out.println(s + "\t" + out);
    }

    public static void main(String[] args) {
        String[] fixed = {
            "0x1p3", "-0x1.8p1", "0X1P-2", "0x.8p1", "0x1p3d", "0x1P3F", "+0x1p0", " 0x1p0 ", "0x1p", "0xp1", "0x.p1",
            "0x1", "0x1.8", "0x1p+3", "0x1p-1074", "0x1p-1075", "0x1.0000000000001p-1075", "0x1.8p-1074",
            "0x1p-1076", "0x0.0000000000001p-1022", "0x1.fffffffffffffp1023", "0x1.fffffffffffff8p1023",
            "0x1.fffffffffffff7ffp1023", "0x1p1024", "0x0p0", "-0x0p0", "0x1.00000000000008p0", "0x1.00000000000018p0",
            "0x1.000000000000080001p0", "0x1.0000000000000800000000000000001p0", "0x123456789abcdef0123p0",
            "0x000000000000000000000001p0", "0x1p99999999999", "0x1p-99999999999", "0xg1p0", "0x1p1.5", "0x1.2.3p0",
            "0x1pd", "0x1p3x", "0x-1p0", "0x1p--3", "0x1ffffffffffffffp0", "0x3ffffffffffffffp-1080",
            "0x.0000000000000000000000001p-900", "0x1.fffffffffffffp-1023", "0x1.ffffffffffffffp-1023",
        };
        for (String s : fixed) row(s);
        Random r = new Random(42);
        String hex = "0123456789abcdef";
        for (int i = 0; i < 300; i++) {
            StringBuilder sb = new StringBuilder(r.nextBoolean() ? "0x" : "-0x");
            int whole = r.nextInt(18);
            for (int j = 0; j < whole; j++) sb.append(hex.charAt(r.nextInt(16)));
            if (r.nextBoolean()) {
                sb.append('.');
                int frac = r.nextInt(20);
                for (int j = 0; j < frac; j++) sb.append(hex.charAt(r.nextInt(16)));
            }
            if (whole == 0 && sb.indexOf(".") < 0) sb.append('1');
            sb.append('p').append(r.nextInt(2300) - 1150);
            row(sb.toString());
        }
    }
}
