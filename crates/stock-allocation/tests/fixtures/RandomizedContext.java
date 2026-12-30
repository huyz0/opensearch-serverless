/*
 * A stand-in for the randomized-testing context OpenSearch's
 * `Randomness` looks for: its draws are the recorded rounds' shuffles.
 * `nextInt(bound)` follows `oss_stock_allocation::Lcg`, so a Rust round
 * started from the same seed shuffles the same way.
 */
package com.carrotsearch.randomizedtesting;

import java.util.Random;

public final class RandomizedContext {
    static final class Draws extends Random {
        long state;

        Draws() {
            super(0);
        }

        @Override
        public int nextInt(int bound) {
            state = state * 6364136223846793005L + 1442695040888963407L;
            int top = (int) (state >>> 33);
            return bound <= 0 ? 0 : top % bound;
        }
    }

    static final RandomizedContext CONTEXT = new RandomizedContext();
    static final Draws DRAWS = new Draws();

    public static RandomizedContext current() {
        return CONTEXT;
    }

    public Random getRandom() {
        return DRAWS;
    }

    /** Starts the draws over from `seed`. */
    public static void reseed(long seed) {
        DRAWS.state = seed;
    }
}
