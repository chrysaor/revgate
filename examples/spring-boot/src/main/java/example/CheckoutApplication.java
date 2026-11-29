package example;

import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.http.ResponseEntity;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.RestController;

@SpringBootApplication
@RestController
public class CheckoutApplication {

    private final long failPercent;

    CheckoutApplication(@Value("${FAIL_PERCENT:0}") String failPercent) {
        this.failPercent = parseFailPercent(failPercent);
    }

    static long parseFailPercent(String value) {
        try {
            long percent = Long.parseUnsignedLong(value);
            if (Long.compareUnsigned(percent, 100) <= 0) {
                return percent;
            }
        } catch (NumberFormatException ignored) {
        }
        throw new IllegalArgumentException(
                "FAIL_PERCENT must be an integer from 0 to 100, got \"" + value + "\"");
    }

    static int status(String index, long failPercent) {
        if (index == null) {
            return 400;
        }
        long i;
        try {
            i = Long.parseUnsignedLong(index);
        } catch (NumberFormatException notAnIndex) {
            return 400;
        }
        return Long.remainderUnsigned(i, 100) < failPercent ? 500 : 200;
    }

    @GetMapping("/checkout")
    ResponseEntity<String> checkout(@RequestParam(name = "i", required = false) String index) {
        int status = status(index, failPercent);
        return ResponseEntity.status(status).body(status + "\n");
    }

    @GetMapping("/healthz")
    String healthz() {
        return "200\n";
    }

    public static void main(String[] args) {
        SpringApplication.run(CheckoutApplication.class, args);
    }
}
