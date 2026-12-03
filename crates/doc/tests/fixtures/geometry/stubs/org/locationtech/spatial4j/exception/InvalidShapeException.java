// Stub for spatial4j 0.7's InvalidShapeException: only its message is used.
package org.locationtech.spatial4j.exception;

public class InvalidShapeException extends RuntimeException {
    public InvalidShapeException(String reason) {
        super(reason);
    }
}
