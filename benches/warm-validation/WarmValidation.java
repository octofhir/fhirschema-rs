import java.io.BufferedReader;
import java.io.ByteArrayInputStream;
import java.io.InputStreamReader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import org.hl7.fhir.model.core.OperationOutcome;
import org.hl7.fhir.model.utilities.formats.FhirFormat;
import org.hl7.fhir.services.renderers.RendererFactory;
import org.hl7.fhir.standalone.terminology.client.TerminologyClientContext;
import org.hl7.fhir.utilities.ByteProvider;
import org.hl7.fhir.utilities.validation.ValidationMessage;
import org.hl7.fhir.validation.ValidationEngine;
import org.hl7.fhir.validation.cli.picocli.CLI;
import org.hl7.fhir.validation.instance.InstanceValidator;
import org.hl7.fhir.validation.service.ValidateSourceParameters;
import org.hl7.fhir.validation.service.ValidationService;

// Let the CLI initialize its normal R4 engine and replace only source handling.
public class WarmValidation extends ValidationService {
    WarmValidation() {
        super(new RendererFactory());
    }

    private static int countErrors(InstanceValidator validator, byte[] bytes, String logPath)
            throws Exception {
        var messages = new ArrayList<ValidationMessage>();
        validator.validate(null, messages, new ByteArrayInputStream(bytes), FhirFormat.JSON);
        int errors = 0;
        for (var message : messages) {
            if (message.getLevel().isError()) {
                errors++;
                if (logPath != null) {
                    System.out.println(logPath + ": " + message.getMessage());
                }
            }
        }
        return errors;
    }

    @Override
    public void validateSources(ValidationEngine engine, ValidateSourceParameters options) throws Exception {
        var files = Files.readAllLines(Path.of(System.getProperty("manifest")));
        var params = options.instanceValidatorParameters();
        var validator = engine.getValidator(FhirFormat.JSON, params);
        var inputs = new byte[files.size()][];
        var baseline = new int[files.size()];
        for (int i = 0; i < files.size(); i++) {
            inputs[i] = Files.readAllBytes(Path.of(files.get(i)));
            baseline[i] = countErrors(validator, inputs[i], files.get(i));
            // Cross-check direct messages against the higher-level API before timing.
            var outcome = engine.validate(files.get(i), ByteProvider.forBytes(inputs[i]),
                    FhirFormat.JSON, params, new ArrayList<>());
            boolean rejected = outcome.getIssueList().stream().anyMatch(issue ->
                    issue.getSeverity() == OperationOutcome.IssueSeverity.ERROR ||
                    issue.getSeverity() == OperationOutcome.IssueSeverity.FATAL);
            if (rejected != (baseline[i] > 0)) {
                throw new IllegalStateException("Inconsistent verdict for " + files.get(i));
            }
        }
        System.out.println("BENCH 0 " + Arrays.toString(baseline));
        System.out.flush();
        var reader = new BufferedReader(new InputStreamReader(System.in));
        for (String line; (line = reader.readLine()) != null; ) {
            int passes = Integer.parseInt(line);
            long start = System.nanoTime();
            for (int pass = 0; pass < passes; pass++) {
                for (int i = 0; i < files.size(); i++) {
                    if (countErrors(validator, inputs[i], null) != baseline[i]) {
                        throw new IllegalStateException("Unstable result for " + files.get(i));
                    }
                }
            }
            long nanos = System.nanoTime() - start;
            System.out.println("BENCH " + nanos + " " + Arrays.toString(baseline));
            System.out.flush();
        }
    }

    public static void main(String[] args) {
        TerminologyClientContext.setCanUseCacheId(true);
        System.exit(new CLI(new WarmValidation()).parseArgsAndExecuteCommand(args));
    }
}
