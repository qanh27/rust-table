-- MySQL dump 10.13  Distrib 8.4.13, for Linux (aarch64)
--
-- Host: localhost    Database: dumpsrc
-- ------------------------------------------------------
-- Server version	8.4.13

/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
/*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;
/*!50503 SET NAMES utf8mb4 */;
/*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;
/*!40103 SET TIME_ZONE='+00:00' */;
/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;

--
-- Table structure for table `Mixed Case`
--

DROP TABLE IF EXISTS `Mixed Case`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `Mixed Case` (
  `select` int NOT NULL,
  `quo``te` text,
  `naÃ¯ve Ã¼nÃ¯code` text,
  `with space` text,
  PRIMARY KEY (`select`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `Mixed Case`
--

LOCK TABLES `Mixed Case` WRITE;
/*!40000 ALTER TABLE `Mixed Case` DISABLE KEYS */;
INSERT INTO `Mixed Case` VALUES (1,'q','Ã©','s');
/*!40000 ALTER TABLE `Mixed Case` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `k_composite`
--

DROP TABLE IF EXISTS `k_composite`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `k_composite` (
  `a` int NOT NULL,
  `b` varchar(10) NOT NULL,
  `v` text,
  PRIMARY KEY (`a`,`b`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `k_composite`
--

LOCK TABLES `k_composite` WRITE;
/*!40000 ALTER TABLE `k_composite` DISABLE KEYS */;
INSERT INTO `k_composite` VALUES (1,'x','one'),(1,'y','two');
/*!40000 ALTER TABLE `k_composite` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `k_generated`
--

DROP TABLE IF EXISTS `k_generated`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `k_generated` (
  `id` int NOT NULL,
  `price` decimal(10,2) DEFAULT NULL,
  `qty` int DEFAULT NULL,
  `total` decimal(12,2) GENERATED ALWAYS AS ((`price` * `qty`)) STORED,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `k_generated`
--

LOCK TABLES `k_generated` WRITE;
/*!40000 ALTER TABLE `k_generated` DISABLE KEYS */;
INSERT INTO `k_generated` (`id`, `price`, `qty`) VALUES (1,2.50,4);
/*!40000 ALTER TABLE `k_generated` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `k_none`
--

DROP TABLE IF EXISTS `k_none`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `k_none` (
  `v` text,
  `n` int DEFAULT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `k_none`
--

LOCK TABLES `k_none` WRITE;
/*!40000 ALTER TABLE `k_none` DISABLE KEYS */;
INSERT INTO `k_none` VALUES ('dup',1),('dup',1);
/*!40000 ALTER TABLE `k_none` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `k_pk`
--

DROP TABLE IF EXISTS `k_pk`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `k_pk` (
  `id` bigint NOT NULL AUTO_INCREMENT,
  `name` varchar(40) NOT NULL DEFAULT 'x',
  `updated_at` timestamp NULL DEFAULT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB AUTO_INCREMENT=3 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `k_pk`
--

LOCK TABLES `k_pk` WRITE;
/*!40000 ALTER TABLE `k_pk` DISABLE KEYS */;
INSERT INTO `k_pk` VALUES (1,'a',NULL),(2,'b',NULL);
/*!40000 ALTER TABLE `k_pk` ENABLE KEYS */;
UNLOCK TABLES;
/*!50003 SET @saved_cs_client      = @@character_set_client */ ;
/*!50003 SET @saved_cs_results     = @@character_set_results */ ;
/*!50003 SET @saved_col_connection = @@collation_connection */ ;
/*!50003 SET character_set_client  = latin1 */ ;
/*!50003 SET character_set_results = latin1 */ ;
/*!50003 SET collation_connection  = latin1_swedish_ci */ ;
/*!50003 SET @saved_sql_mode       = @@sql_mode */ ;
/*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION' */ ;
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`localhost`*/ /*!50003 TRIGGER `k_pk_touch` BEFORE UPDATE ON `k_pk` FOR EACH ROW SET NEW.updated_at = NOW() */;;
DELIMITER ;
/*!50003 SET sql_mode              = @saved_sql_mode */ ;
/*!50003 SET character_set_client  = @saved_cs_client */ ;
/*!50003 SET character_set_results = @saved_cs_results */ ;
/*!50003 SET collation_connection  = @saved_col_connection */ ;

--
-- Table structure for table `k_unique_notnull`
--

DROP TABLE IF EXISTS `k_unique_notnull`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `k_unique_notnull` (
  `code` varchar(10) NOT NULL,
  `v` text,
  UNIQUE KEY `code` (`code`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `k_unique_notnull`
--

LOCK TABLES `k_unique_notnull` WRITE;
/*!40000 ALTER TABLE `k_unique_notnull` DISABLE KEYS */;
INSERT INTO `k_unique_notnull` VALUES ('A','1'),('B','2');
/*!40000 ALTER TABLE `k_unique_notnull` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `k_unique_nullable`
--

DROP TABLE IF EXISTS `k_unique_nullable`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `k_unique_nullable` (
  `code` varchar(10) DEFAULT NULL,
  `v` text,
  UNIQUE KEY `code` (`code`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `k_unique_nullable`
--

LOCK TABLES `k_unique_nullable` WRITE;
/*!40000 ALTER TABLE `k_unique_nullable` DISABLE KEYS */;
INSERT INTO `k_unique_nullable` VALUES (NULL,'n'),('A','a');
/*!40000 ALTER TABLE `k_unique_nullable` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `types_my`
--

DROP TABLE IF EXISTS `types_my`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `types_my` (
  `id` int NOT NULL,
  `label` varchar(40) NOT NULL,
  `c_tinyint` tinyint DEFAULT NULL,
  `c_utinyint` tinyint unsigned DEFAULT NULL,
  `c_smallint` smallint DEFAULT NULL,
  `c_mediumint` mediumint DEFAULT NULL,
  `c_int` int DEFAULT NULL,
  `c_bigint` bigint DEFAULT NULL,
  `c_ubigint` bigint unsigned DEFAULT NULL,
  `c_decimal` decimal(65,30) DEFAULT NULL,
  `c_float` float DEFAULT NULL,
  `c_double` double DEFAULT NULL,
  `c_bit` bit(8) DEFAULT NULL,
  `c_bool` tinyint(1) DEFAULT NULL,
  `c_char` char(5) DEFAULT NULL,
  `c_varchar` varchar(255) DEFAULT NULL,
  `c_text` longtext,
  `c_binary` varbinary(16) DEFAULT NULL,
  `c_blob` longblob,
  `c_enum` enum('sad','ok','happy') DEFAULT NULL,
  `c_set` set('a','b','c') DEFAULT NULL,
  `c_date` date DEFAULT NULL,
  `c_time` time(6) DEFAULT NULL,
  `c_datetime` datetime(6) DEFAULT NULL,
  `c_timestamp` timestamp NULL DEFAULT NULL,
  `c_year` year DEFAULT NULL,
  `c_json` json DEFAULT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `types_my`
--

LOCK TABLES `types_my` WRITE;
/*!40000 ALTER TABLE `types_my` DISABLE KEYS */;
INSERT INTO `types_my` VALUES (1,'all null',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL),(2,'typical',1,200,2,3,4,5,6,12.500000000000000000000000000000,1.5,2.25,0xAA,1,'abc','v','hello',0x00FF,0xDEADBEEF,'ok','a,c','2026-12-06','11:30:00.000000','2026-12-06 11:30:00.000000','2026-12-06 11:30:00',2026,'{\"a\": 1}'),(3,'extremes',-128,255,-32768,-8388608,-2147483648,-9223372036854775808,18446744073709551615,12345678901234567890123456789012345.123456789012345678901234567890,-3.40282e38,1.7976931348623157e308,0x00,0,'','','emoji ðŸ˜€ rtl ×©×œ×•× tab	here','','','happy','','1000-01-01','-838:59:59.000000','9999-12-31 23:59:59.999999','1970-01-01 00:00:01',1901,'{\"big\": 1.2345678901234566e29, \"deep\": {\"a\": {\"b\": [1, [2, [3]]]}}}'),(4,'zero dates',0,0,0,0,0,0,0,0.000000000000000000000000000000,0,0,0x01,NULL,'',' padded ','line1\nline2',NULL,NULL,'sad','a,b,c','0000-00-00','838:59:59.000000','0000-00-00 00:00:00.000000',NULL,0000,'null');
/*!40000 ALTER TABLE `types_my` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Temporary view structure for view `v_pk`
--

DROP TABLE IF EXISTS `v_pk`;
/*!50001 DROP VIEW IF EXISTS `v_pk`*/;
SET @saved_cs_client     = @@character_set_client;
/*!50503 SET character_set_client = utf8mb4 */;
/*!50001 CREATE VIEW `v_pk` AS SELECT 
 1 AS `id`,
 1 AS `name`*/;
SET character_set_client = @saved_cs_client;

--
-- Dumping routines for database 'dumpsrc'
--

--
-- Final view structure for view `v_pk`
--

/*!50001 DROP VIEW IF EXISTS `v_pk`*/;
/*!50001 SET @saved_cs_client          = @@character_set_client */;
/*!50001 SET @saved_cs_results         = @@character_set_results */;
/*!50001 SET @saved_col_connection     = @@collation_connection */;
/*!50001 SET character_set_client      = latin1 */;
/*!50001 SET character_set_results     = latin1 */;
/*!50001 SET collation_connection      = latin1_swedish_ci */;
/*!50001 CREATE ALGORITHM=UNDEFINED */
/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */
/*!50001 VIEW `v_pk` AS select `k_pk`.`id` AS `id`,`k_pk`.`name` AS `name` from `k_pk` */;
/*!50001 SET character_set_client      = @saved_cs_client */;
/*!50001 SET character_set_results     = @saved_cs_results */;
/*!50001 SET collation_connection      = @saved_col_connection */;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;

/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;
/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;
/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
/*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;
/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;
/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;

-- Dump completed
