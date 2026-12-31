/*
 * Records what OpenSearch 3.10.0's MapperService makes of a mapping update,
 * as MetadataMappingService's put-mapping executor runs it on the cluster
 * manager: the index's mapping merged with MAPPING_RECOVERY, the update
 * parsed, simulated, then merged with MAPPING_UPDATE, the merged source
 * read back. Input: cases.txt; output: recorded.txt (see README.md).
 */
package org.opensearch.index.mapper;

import org.opensearch.Version;
import org.opensearch.analysis.common.CommonAnalysisModulePlugin;
import org.opensearch.cluster.metadata.IndexMetadata;
import org.opensearch.cluster.metadata.MappingMetadata;
import org.opensearch.common.compress.CompressedXContent;
import org.opensearch.common.settings.Settings;
import org.opensearch.core.common.bytes.BytesArray;
import org.opensearch.core.xcontent.MediaTypeRegistry;
import org.opensearch.core.xcontent.NamedXContentRegistry;
import org.opensearch.env.Environment;
import org.opensearch.index.IndexSettings;
import org.opensearch.index.analysis.IndexAnalyzers;
import org.opensearch.index.similarity.SimilarityService;
import org.opensearch.indices.IndicesModule;
import org.opensearch.indices.analysis.AnalysisModule;
import org.opensearch.plugins.AnalysisPlugin;
import org.opensearch.plugins.MapperPlugin;

import java.io.BufferedWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

public class MappingRecordings {

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        Path home = Files.createTempDirectory("mapping-recordings");
        Settings nodeSettings = Settings.builder().put("path.home", home.toString()).build();
        Environment env = new Environment(nodeSettings, null);
        AnalysisModule analysis = new AnalysisModule(env, List.<AnalysisPlugin>of(new CommonAnalysisModulePlugin()));
        IndicesModule indices = new IndicesModule(List.<MapperPlugin>of(new MapperExtrasModulePlugin()));

        List<String> lines = Files.readAllLines(dir.resolve("cases.txt"), StandardCharsets.UTF_8);
        try (BufferedWriter out = Files.newBufferedWriter(dir.resolve("recorded.txt"), StandardCharsets.UTF_8)) {
            String name = null;
            String settings = "{}";
            String existing = null;
            List<String> updates = new ArrayList<>();
            for (String line : lines) {
                if (line.isEmpty() || line.startsWith("#")) {
                    continue;
                }
                int sp = line.indexOf(' ');
                String key = sp < 0 ? line : line.substring(0, sp);
                String rest = sp < 0 ? "" : line.substring(sp + 1);
                switch (key) {
                    case "case" -> {
                        name = rest;
                        settings = "{}";
                        existing = null;
                        updates = new ArrayList<>();
                    }
                    case "settings" -> settings = rest;
                    case "existing" -> existing = rest;
                    case "update", "update!" -> updates.add(rest);
                    case "doc" -> updates.add("doc " + rest);
                    case "end" -> {
                        out.write("case " + name + "\n");
                        run(out, analysis, indices, settings, existing, updates);
                        out.write("end\n");
                    }
                    default -> throw new IllegalArgumentException("unknown line: " + line);
                }
            }
        }
    }

    private static void run(
        BufferedWriter out,
        AnalysisModule analysis,
        IndicesModule indices,
        String settingsJson,
        String existing,
        List<String> updates
    ) throws Exception {
        Settings indexSettings = Settings.builder()
            .put(IndexMetadata.SETTING_VERSION_CREATED, Version.CURRENT)
            .put(IndexMetadata.SETTING_NUMBER_OF_SHARDS, 1)
            .put(IndexMetadata.SETTING_NUMBER_OF_REPLICAS, 0)
            .loadFromSource(settingsJson, org.opensearch.common.xcontent.XContentType.JSON)
            .build();
        IndexMetadata.Builder md = IndexMetadata.builder("idx").settings(indexSettings);
        if (existing != null) {
            md.putMapping(new MappingMetadata(new CompressedXContent(existing)));
        }
        IndexMetadata metadata = md.build();
        IndexSettings is = new IndexSettings(metadata, Settings.EMPTY);
        IndexAnalyzers analyzers = analysis.getAnalysisRegistry().build(is);
        SimilarityService similarity = new SimilarityService(is, null, Collections.emptyMap());
        MapperService mapperService = new MapperService(
            is,
            analyzers,
            NamedXContentRegistry.EMPTY,
            similarity,
            indices.getMapperRegistry(),
            () -> null,
            () -> false,
            null
        );
        try {
            mapperService.merge(metadata, MapperService.MergeReason.MAPPING_RECOVERY);
        } catch (Exception e) {
            out.write("existing_error " + describe(e) + "\n");
            return;
        }
        if (mapperService.documentMapper() != null) {
            out.write("existing_out " + mapperService.documentMapper().mappingSource().string() + "\n");
        }
        for (String line : updates) {
            String update = line;
            if (line.startsWith("doc ")) {
                // What a data node sends after indexing the document: the
                // dynamic mapping update, as MappingUpdatedAction writes it.
                DocumentMapper mapper = mapperService.documentMapperWithAutoCreate().getDocumentMapper();
                ParsedDocument doc;
                try {
                    doc = mapper.parse(
                        new SourceToParse("idx", "1", new BytesArray(line.substring(4)), MediaTypeRegistry.JSON)
                    );
                } catch (Exception e) {
                    out.write("doc_error " + describe(e) + "\n");
                    continue;
                }
                if (doc.dynamicMappingsUpdate() == null) {
                    out.write("doc_update none\n");
                    continue;
                }
                update = doc.dynamicMappingsUpdate().toString();
                out.write("doc_update " + update + "\n");
            }
            CompressedXContent source = new CompressedXContent(update);
            try {
                DocumentMapper existingMapper = mapperService.documentMapper();
                CompressedXContent existingSource = existingMapper == null ? null : existingMapper.mappingSource();
                DocumentMapper newMapper = mapperService.parse(MapperService.SINGLE_MAPPING_NAME, source);
                if (existingMapper != null) {
                    existingMapper.merge(newMapper.mapping(), MapperService.MergeReason.MAPPING_UPDATE);
                }
                DocumentMapper merged = mapperService.merge(
                    MapperService.SINGLE_MAPPING_NAME,
                    source,
                    MapperService.MergeReason.MAPPING_UPDATE
                );
                CompressedXContent updated = merged.mappingSource();
                boolean changed = existingSource == null || existingSource.equals(updated) == false;
                out.write("merged " + (changed ? "1 " : "0 ") + updated.string() + "\n");
            } catch (Exception e) {
                out.write("error " + describe(e) + "\n");
            }
        }
    }

    private static String describe(Throwable e) {
        String message = String.valueOf(e.getMessage()).replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t");
        return e.getClass().getSimpleName() + " " + message;
    }
}
